use std::fmt::{self, Display};

use serde::{Serialize, Serializer, ser::SerializeMap};

use crate::{FormattedText, base_component::BaseComponent, component::fmt_with_siblings};

/// Where an [`NbtComponent`] reads its NBT from.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NbtSource {
    /// The entities an entity selector finds.
    Entity(String),
    /// The block entity at a position, written like in a command (`~ ~1 ~`).
    Block(String),
    /// A command storage, by its identifier.
    Storage(String),
}

impl NbtSource {
    /// The fields a source can be in, in the order vanilla looks for them.
    const KEYS: [&'static str; 3] = ["entity", "block", "storage"];

    /// The source in the field `key`, which is one of [`Self::KEYS`].
    fn new(key: &str, value: String) -> Option<Self> {
        Some(match key {
            "entity" => Self::Entity(value),
            "block" => Self::Block(value),
            "storage" => Self::Storage(value),
            _ => return None,
        })
    }

    /// The first source that `field` has a string for. `field` is given the
    /// name of each field a source can be in.
    pub(crate) fn find(mut field: impl FnMut(&str) -> Option<String>) -> Option<Self> {
        Self::KEYS
            .into_iter()
            .find_map(|key| Self::new(key, field(key)?))
    }

    /// The name of the field this source is in.
    pub fn key(&self) -> &'static str {
        match self {
            Self::Entity(_) => "entity",
            Self::Block(_) => "block",
            Self::Storage(_) => "storage",
        }
    }

    /// The selector, position or identifier.
    pub fn value(&self) -> &str {
        match self {
            Self::Entity(v) | Self::Block(v) | Self::Storage(v) => v,
        }
    }
}

/// A component that shows NBT read from an entity, a block entity or a
/// command storage.
///
/// The server replaces it with the NBT before sending it, so a client only
/// gets one that the server left unresolved, and vanilla shows that as
/// nothing.
#[derive(Clone, Debug, PartialEq)]
pub struct NbtComponent {
    pub base: BaseComponent,
    /// The NBT path to read, like `Inventory[0].id`.
    pub nbt: String,
    /// Whether the NBT that is read is parsed as a component, instead of
    /// being shown as text.
    pub interpret: bool,
    /// What goes between the values when the path matches several. Vanilla
    /// uses `, ` if this is `None`.
    pub separator: Option<Box<FormattedText>>,
    pub source: NbtSource,
}

impl NbtComponent {
    pub fn new(nbt: impl Into<String>, source: NbtSource) -> Self {
        Self {
            base: BaseComponent::new(),
            nbt: nbt.into(),
            interpret: false,
            separator: None,
            source,
        }
    }
}

impl Serialize for NbtComponent {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut state = serializer.serialize_map(None)?;
        state.serialize_entry("nbt", &self.nbt)?;
        if self.interpret {
            state.serialize_entry("interpret", &true)?;
        }
        if let Some(separator) = &self.separator {
            state.serialize_entry("separator", separator)?;
        }
        state.serialize_entry(self.source.key(), self.source.value())?;
        self.base.serialize_map::<S>(&mut state)?;
        state.end()
    }
}

#[cfg(feature = "simdnbt")]
impl simdnbt::Serialize for NbtComponent {
    fn to_compound(self) -> simdnbt::owned::NbtCompound {
        crate::component::component_compound(&FormattedText::Nbt(self))
    }
}

impl Display for NbtComponent {
    /// Writes the siblings. Unresolved NBT has no text of its own.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt_with_siblings(f, "", &self.base)
    }
}

impl From<NbtComponent> for FormattedText {
    fn from(c: NbtComponent) -> Self {
        FormattedText::Nbt(c)
    }
}
