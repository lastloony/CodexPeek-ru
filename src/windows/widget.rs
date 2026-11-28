//! Calculates the DPI-independent layout of the taskbar widget.

/// An integer pixel rectangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    /// The left coordinate.
    pub left: i32,
    /// The top coordinate.
    pub top: i32,
    /// The right coordinate.
    pub right: i32,
    /// The bottom coordinate.
    pub bottom: i32,
}

impl Rect {
    /// Creates a rectangle using its corner coordinates.
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    /// Returns the width of the rectangle.
    pub const fn width(self) -> i32 {
        self.right - self.left
    }

    /// Returns the height of the rectangle.
    pub const fn height(self) -> i32 {
        self.bottom - self.top
    }

    /// Returns whether the rectangle is completely contained within another rectangle.
    pub const fn is_inside(self, other: Self) -> bool {
        self.left >= other.left
            && self.top >= other.top
            && self.right <= other.right
            && self.bottom <= other.bottom
    }

    /// Returns whether the rectangle intersects with another rectangle.
    pub const fn intersects(self, other: Self) -> bool {
        self.left < other.right
            && self.right > other.left
            && self.top < other.bottom
            && self.bottom > other.top
    }
}

/// Rounds a logical coordinate specified with DPI to a physical coordinate of the given DPI
/// (96-DPI).
pub fn logical_to_physical(value: i32, dpi: u32) -> i32 {
    scale_round(value, dpi.max(1), 96)
}

fn scale_round(value: i32, numerator: u32, denominator: u32) -> i32 {
    let product = i64::from(value) * i64::from(numerator);
    let adjustment = i64::from(denominator) / 2;
    let rounded = if product < 0 {
        product - adjustment
    } else {
        product + adjustment
    };
    (rounded / i64::from(denominator)) as i32
}
