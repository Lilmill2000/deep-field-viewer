//! The one table of the controls' colours and sizes: item V5 fills this in
//! from 1.1.0's dark palette, R7 from Windows' high-contrast colours and "Text
//! size".

/// What a colour is used for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Role {
    /// Behind everything.
    Window,
    /// Behind what can be typed in or picked from.
    Field,
    Button,
    Frame,
    #[default]
    Text,
    /// Words that matter less, and those of a control that is off.
    Dim,
    /// The keyboard's node, a tick, what is picked.
    Highlight,
    /// The read-outs: fine, worth a look, wrong.
    Good,
    Warn,
    Bad,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Style {
    pub dpi: u32,
    /// The size of the words, 1.0 for the usual.
    pub text: f64,
    /// By `Role`, in its order.
    pub colours: [[u8; 3]; 10],
}

impl Style {
    pub fn colour(&self, role: Role) -> [u8; 3] {
        self.colours[role as usize]
    }
}
