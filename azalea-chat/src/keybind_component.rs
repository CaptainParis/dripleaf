use std::fmt::{self, Display};

use serde::{Serialize, Serializer, ser::SerializeMap};

use crate::{FormattedText, base_component::BaseComponent, component::fmt_with_siblings};

/// A component that shows the key bound to an action, like `key.jump`.
#[derive(Clone, Debug, PartialEq)]
pub struct KeybindComponent {
    pub base: BaseComponent,
    /// The name of the key mapping, like `key.inventory`.
    pub keybind: String,
}

impl KeybindComponent {
    pub fn new(keybind: impl Into<String>) -> Self {
        Self {
            base: BaseComponent::new(),
            keybind: keybind.into(),
        }
    }

    /// The text this component is shown as.
    ///
    /// A vanilla client shows the name of the key the player bound to the
    /// action. Azalea has no key bindings, so like vanilla does for a key
    /// mapping it doesn't know, this is the translated name of the action
    /// (`Jump` for `key.jump`), or the keybind itself if it has none.
    pub fn display_name(&self) -> &str {
        azalea_language::get(&self.keybind).unwrap_or(&self.keybind)
    }
}

impl Serialize for KeybindComponent {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut state = serializer.serialize_map(None)?;
        state.serialize_entry("keybind", &self.keybind)?;
        self.base.serialize_map::<S>(&mut state)?;
        state.end()
    }
}

#[cfg(feature = "simdnbt")]
impl simdnbt::Serialize for KeybindComponent {
    fn to_compound(self) -> simdnbt::owned::NbtCompound {
        crate::component::component_compound(&FormattedText::Keybind(self))
    }
}

impl Display for KeybindComponent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt_with_siblings(f, self.display_name(), &self.base)
    }
}

impl From<KeybindComponent> for FormattedText {
    fn from(c: KeybindComponent) -> Self {
        FormattedText::Keybind(c)
    }
}
