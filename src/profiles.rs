use std::{
    fmt,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

/// The maximum number of usage profiles that can be managed, including system profiles.
pub const MAX_USAGE_PROFILES: usize = 8;

const MAX_PROFILE_LABEL_SCALARS: usize = 40;

/// A stable identifier for a profile to query Codex usage.
#[derive(Clone, Copy, Debug, Deserialize, Hash, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageProfileId {
    /// A system profile representing the default Codex environment for the current user account; it
    /// is immutable.
    System,
    /// A numeric identifier for the isolated Codex environment created by the application.
    Managed(u32),
}

/// A data structure representing a managed usage profile.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct ManagedUsageProfile {
    sequence: u32,
    label: String,
}

impl ManagedUsageProfile {
    /// Returns the stable numeric identifier of the profile as a `UsageProfileId` .
    pub fn id(&self) -> UsageProfileId {
        UsageProfileId::Managed(self.sequence)
    }

    /// Returns the validated profile name to display on the user interface.
    pub fn label(&self) -> &str {
        &self.label
    }
}

/// A data structure containing a list of system profiles and managed profiles, along with the
/// current selection state.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct UsageProfileCatalog {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    system_label: Option<String>,
    managed: Vec<ManagedUsageProfile>,
    selected: UsageProfileId,
    next_sequence: u32,
}

impl Default for UsageProfileCatalog {
    fn default() -> Self {
        Self {
            system_label: None,
            managed: Vec::new(),
            selected: UsageProfileId::System,
            next_sequence: 1,
        }
    }
}

impl UsageProfileCatalog {
    /// Validates the stored value and reference integrity of the catalog.
    ///
    /// Safely rejects invalid data, and the caller must select a configuration recovery procedure.
    pub fn validate(&self) -> Result<(), ProfileValidationError> {
        if self.next_sequence == 0 {
            return Err(ProfileValidationError::InvalidId);
        }
        if self.managed.len() + 1 > MAX_USAGE_PROFILES {
            return Err(ProfileValidationError::TooManyProfiles);
        }

        if let Some(system_label) = &self.system_label {
            if normalize_profile_label(system_label)? != *system_label {
                return Err(ProfileValidationError::InvalidLabel);
            }
        }

        for (index, profile) in self.managed.iter().enumerate() {
            if profile.sequence == 0 || profile.sequence >= self.next_sequence {
                return Err(ProfileValidationError::InvalidId);
            }
            if normalize_profile_label(&profile.label)? != profile.label {
                return Err(ProfileValidationError::InvalidLabel);
            }
            if self.managed[..index].iter().any(|other| {
                other.label.to_lowercase() == profile.label.to_lowercase()
                    || other.sequence == profile.sequence
            }) || self.system_label.as_deref().is_some_and(|system_label| {
                system_label.to_lowercase() == profile.label.to_lowercase()
            }) {
                return Err(ProfileValidationError::DuplicateLabel);
            }
        }

        if !self.contains(self.selected) {
            return Err(ProfileValidationError::InvalidId);
        }

        Ok(())
    }

    /// Adds a new managed profile and returns the created profile information.
    ///
    /// Does not add a profile if the maximum number of profiles, including system profiles, is
    /// exceeded.
    pub fn add(&mut self, label: &str) -> Result<ManagedUsageProfile, ProfileValidationError> {
        let label = self.validate_new_label(label, None)?;
        if self.managed.len() + 1 >= MAX_USAGE_PROFILES {
            return Err(ProfileValidationError::TooManyProfiles);
        }
        if self.next_sequence == 0 {
            return Err(ProfileValidationError::InvalidId);
        }

        let profile = ManagedUsageProfile {
            sequence: self.next_sequence,
            label,
        };
        self.next_sequence = self
            .next_sequence
            .checked_add(1)
            .ok_or(ProfileValidationError::InvalidId)?;
        self.managed.push(profile.clone());
        Ok(profile)
    }

    /// Renames a specified usage profile's display name.
    ///
    /// Saves the system profile name without changing the selection state or execution environment.
    /// It rejects duplicate names (case-insensitive) and invalid names.
    pub fn rename(
        &mut self,
        id: UsageProfileId,
        label: &str,
    ) -> Result<(), ProfileValidationError> {
        match id {
            UsageProfileId::System => {
                self.system_label = Some(self.validate_new_label(label, Some(id))?);
            }
            UsageProfileId::Managed(sequence) => {
                let index = self
                    .index_of(sequence)
                    .ok_or(ProfileValidationError::InvalidId)?;
                self.managed[index].label = self.validate_new_label(label, Some(id))?;
            }
        }
        Ok(())
    }

    /// Selects a profile to display usage; it must be a valid `UsageProfileId` .
    ///
    /// Cannot select a management profile if the ID is zero or does not exist.
    pub fn select(&mut self, id: UsageProfileId) -> Result<(), ProfileValidationError> {
        if !self.contains(id) {
            return Err(ProfileValidationError::InvalidId);
        }
        self.selected = id;
        Ok(())
    }

    /// Deletes a management profile.
    ///
    /// If the target profile is selected, the selection state safely reverts to the system profile.
    pub fn remove(&mut self, id: UsageProfileId) -> Result<(), ProfileValidationError> {
        let UsageProfileId::Managed(sequence) = id else {
            return Err(ProfileValidationError::SystemProfileImmutable);
        };
        let index = self
            .index_of(sequence)
            .ok_or(ProfileValidationError::InvalidId)?;
        self.managed.remove(index);
        if self.selected == id {
            self.selected = UsageProfileId::System;
        }
        Ok(())
    }

    /// Returns the managed usage profiles in the order they were created.
    pub fn managed(&self) -> &[ManagedUsageProfile] {
        &self.managed
    }

    /// Returns the display name of the system profile specified by the user.
    ///
    /// Returns `None` if the name is missing from an existing configuration or the default catalog;
    /// in this case, the caller must display a localized default name.
    pub fn system_label(&self) -> Option<&str> {
        self.system_label.as_deref()
    }

    /// Returns the currently selected profile ID.
    pub fn selected(&self) -> UsageProfileId {
        self.selected
    }

    /// Returns `true` if the profile ID is valid within the current catalog.
    pub(crate) fn contains(&self, id: UsageProfileId) -> bool {
        match id {
            UsageProfileId::System => true,
            UsageProfileId::Managed(sequence) => self.index_of(sequence).is_some(),
        }
    }

    /// Returns a unique identifier for a managed profile that can be used by the `add` function.
    pub(crate) fn next_managed_id(&self) -> Option<UsageProfileId> {
        (self.next_sequence != 0).then_some(UsageProfileId::Managed(self.next_sequence))
    }

    fn index_of(&self, sequence: u32) -> Option<usize> {
        (sequence != 0).then_some(())?;
        self.managed
            .iter()
            .position(|profile| profile.sequence == sequence)
    }

    fn validate_new_label(
        &self,
        label: &str,
        current: Option<UsageProfileId>,
    ) -> Result<String, ProfileValidationError> {
        let normalized = normalize_profile_label(label)?;
        let normalized_key = normalized.to_lowercase();
        let conflicts_with_system = current != Some(UsageProfileId::System)
            && self
                .system_label
                .as_deref()
                .is_some_and(|system_label| system_label.to_lowercase() == normalized_key);
        let conflicts_with_managed = self.managed.iter().any(|profile| {
            current != Some(profile.id()) && profile.label.to_lowercase() == normalized_key
        });
        if conflicts_with_system || conflicts_with_managed {
            return Err(ProfileValidationError::DuplicateLabel);
        }
        Ok(normalized)
    }
}

/// A safe classification for a profile error when the profile name or profile ID violates domain
/// rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileValidationError {
    /// Indicates that the profile name is empty or uses an invalid profile name in the path.
    InvalidLabel,
    /// Indicates that the profile name is the same but with different capitalization, unlike other
    /// profiles.
    DuplicateLabel,
    /// Exceeds the maximum number of profiles allowed, including system profiles.
    TooManyProfiles,
    /// Represents an invalid or unsafe managed profile identifier.
    InvalidId,
    /// Attempts to delete an immutable system profile.
    SystemProfileImmutable,
}

/// Validates the user-provided profile label, converting it to a display name and removing
/// whitespace.
///
/// Specifies the format requirements for the normalized profile label: a Unicode scalar value of 1
/// to 40 characters, without control characters or path separators. `.` and `..` full matches are
/// rejected, but a period within the display name is allowed.
pub fn normalize_profile_label(label: &str) -> Result<String, ProfileValidationError> {
    let normalized = label.trim();
    if label.chars().any(char::is_control)
        || normalized.is_empty()
        || matches!(normalized, "." | "..")
        || normalized.chars().count() > MAX_PROFILE_LABEL_SCALARS
        || normalized
            .chars()
            .any(|character| matches!(character, '/' | '\\'))
    {
        return Err(ProfileValidationError::InvalidLabel);
    }
    Ok(normalized.to_owned())
}

/// Derives the fixed configuration path for the UsageProfileRoot directory for a managed profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageProfileRoot {
    base: PathBuf,
}

/// Provides an isolated context for running Codex child processes for a specific usage profile.
///
/// The actual path of a profile is not included in debug output and is derived only from a trusted
/// `UsageProfileRoot` . System profiles use the Codex environment of the current process directly.
#[derive(Clone, PartialEq, Eq)]
pub struct ProfileExecutionContext {
    id: UsageProfileId,
    codex_home: Option<PathBuf>,
    force_file_credentials: bool,
}

impl ProfileExecutionContext {
    /// Generates a system context using the default Codex environment for the current user account.
    ///
    /// The returned context does not add any environment variables or credential store settings to
    /// child processes.
    pub fn system() -> Self {
        Self {
            id: UsageProfileId::System,
            codex_home: None,
            force_file_credentials: false,
        }
    }

    /// Creates an execution context using the managed Codex environment for a specific managed
    /// profile.
    ///
    /// Derives the isolated path from `root` and `id` . Rejects system profiles or invalid managed
    /// identifiers, and prevents the caller from injecting arbitrary paths.
    pub fn managed(
        root: &UsageProfileRoot,
        id: UsageProfileId,
    ) -> Result<Self, ProfileValidationError> {
        Ok(Self {
            id,
            codex_home: Some(root.codex_home(id)?),
            force_file_credentials: true,
        })
    }

    /// Returns the stable profile identifier represented by this context.
    pub fn id(&self) -> UsageProfileId {
        self.id
    }

    pub(crate) fn codex_home(&self) -> Option<&Path> {
        self.codex_home.as_deref()
    }

    pub(crate) fn force_file_credentials(&self) -> bool {
        self.force_file_credentials
    }
}

impl fmt::Debug for ProfileExecutionContext {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProfileExecutionContext")
            .field("id", &self.id)
            .field("managed", &self.codex_home.is_some())
            .finish()
    }
}

impl UsageProfileRoot {
    /// Creates a profile path derivation generator using the application data root.
    pub fn new(base: PathBuf) -> Self {
        Self { base }
    }

    /// Returns the isolated Codex home path for a specified managed profile.
    ///
    /// Rejects system profiles and the number 0, preventing the creation of external paths. User
    /// input is not included directly in the path.
    pub fn codex_home(&self, id: UsageProfileId) -> Result<PathBuf, ProfileValidationError> {
        Ok(self.managed_directory(id)?.join("codex-home"))
    }

    /// Derives the app-exclusive directory from a numeric identifier for a managed profile.
    ///
    /// Used only within a file system transaction, rejects system profiles and the number 0. The
    /// returned path is a boundary for isolating the entire profile within the same volume and does
    /// not include user input.
    pub(crate) fn managed_directory(
        &self,
        id: UsageProfileId,
    ) -> Result<PathBuf, ProfileValidationError> {
        let UsageProfileId::Managed(sequence) = id else {
            return Err(ProfileValidationError::InvalidId);
        };
        if sequence == 0 {
            return Err(ProfileValidationError::InvalidId);
        }

        Ok(self
            .base
            .join("profiles")
            .join(format!("profile-{sequence:04}")))
    }

    /// Returns the base application data directory for the profile path.
    pub fn base(&self) -> &Path {
        &self.base
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{ProfileExecutionContext, UsageProfileId, UsageProfileRoot};

    #[test]
    fn execution_context_debug_redacts_managed_profile_path() {
        let root = UsageProfileRoot::new(PathBuf::from(r"C:\never-log-this"));
        let context = ProfileExecutionContext::managed(&root, UsageProfileId::Managed(2)).unwrap();

        let debug = format!("{context:?}");

        assert!(debug.contains("Managed(2)"));
        assert!(debug.contains("managed: true"));
        assert!(!debug.contains("never-log-this"));
        assert!(!debug.contains("codex-home"));
    }
}
