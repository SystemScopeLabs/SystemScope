//! M6.4's pinned findings (`docs/m6-design.md` §22): each race's script, the one the
//! search found for those it must find (§23.9) and the witness for R6 and R7, with the
//! `outcome` ordinal it diverges at.

use systemscope_runtime::script::Script;
use systemscope_rv32::m5ref;

use crate::m5::races::Race;

/// A race's failing script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pinned {
    /// The race.
    pub race: Race,
    /// The script.
    pub script: Script,
    /// The `outcome` ordinal it diverges at.
    pub ordinal: u64,
}

/// Every race's pinned finding, in race order.
pub fn pinned() -> Vec<Pinned> {
    // The required races' findings are one shift of a timer wake each.
    let shift = |race, wake, s, ordinal| Pinned {
        race,
        script: Script {
            shifts: vec![((m5ref::TIMER.0, wake), s)],
            ..Script::default()
        },
        ordinal,
    };
    let witness = |race: Race| {
        let (script, ordinal) = race.witness().expect("a narrow race's witness");
        Pinned {
            race,
            script,
            ordinal,
        }
    };
    vec![
        shift(Race::R1, 18, -571, 19),
        shift(Race::R2, 46, 3885, 19),
        shift(Race::R3, 9, -3156, 15),
        shift(Race::R5, 69, -3518, 12),
        witness(Race::R6),
        witness(Race::R7),
        shift(Race::R8, 79, -682, 12),
    ]
}
