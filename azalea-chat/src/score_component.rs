use std::fmt::{self, Display};

use serde::{Serialize, Serializer, ser::SerializeMap};

use crate::{FormattedText, base_component::BaseComponent, component::fmt_with_siblings};

/// A component that shows a scoreboard score.
///
/// The server replaces it with the score before sending it, so a client only
/// gets one that the server left unresolved, and vanilla shows that as
/// nothing.
#[derive(Clone, Debug, PartialEq)]
pub struct ScoreComponent {
    pub base: BaseComponent,
    /// The score holder, which is a name or an entity selector.
    pub name: String,
    /// The name of the objective.
    pub objective: String,
}

impl ScoreComponent {
    pub fn new(name: impl Into<String>, objective: impl Into<String>) -> Self {
        Self {
            base: BaseComponent::new(),
            name: name.into(),
            objective: objective.into(),
        }
    }
}

impl Serialize for ScoreComponent {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Score<'a> {
            name: &'a str,
            objective: &'a str,
        }

        let mut state = serializer.serialize_map(None)?;
        state.serialize_entry(
            "score",
            &Score {
                name: &self.name,
                objective: &self.objective,
            },
        )?;
        self.base.serialize_map::<S>(&mut state)?;
        state.end()
    }
}

#[cfg(feature = "simdnbt")]
impl simdnbt::Serialize for ScoreComponent {
    fn to_compound(self) -> simdnbt::owned::NbtCompound {
        crate::component::component_compound(&FormattedText::Score(self))
    }
}

impl Display for ScoreComponent {
    /// Writes the siblings. An unresolved score has no text of its own.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt_with_siblings(f, "", &self.base)
    }
}

impl From<ScoreComponent> for FormattedText {
    fn from(c: ScoreComponent) -> Self {
        FormattedText::Score(c)
    }
}
