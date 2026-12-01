//! Access levels shared by the browser and computer-use protocols.

use serde::{Deserialize, Serialize};

/// How much access a user grants an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum GrantLevel {
    #[default]
    None,
    Read,
    Control,
}

impl GrantLevel {
    /// Whether this level meets the access an operation requires.
    pub fn allows(self, required: GrantLevel) -> bool {
        self.rank() >= required.rank()
    }

    /// Written as a match, not as a derived `Ord`, so that adding a level
    /// forces someone to say where it sits rather than inheriting a position
    /// from where it happened to be typed.
    fn rank(self) -> u8 {
        match self {
            GrantLevel::None => 0,
            GrantLevel::Read => 1,
            GrantLevel::Control => 2,
        }
    }
}
