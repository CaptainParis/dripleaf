#[cfg(all(feature = "azalea-buf", feature = "simdnbt"))]
use std::io::{self, Cursor, Write};
use std::{
    fmt::{self, Display},
    sync::LazyLock,
};

#[cfg(all(feature = "azalea-buf", feature = "simdnbt"))]
use azalea_buf::{AzBuf, BufReadError};
use serde::{Deserialize, Deserializer, Serialize, de};

use crate::{
    base_component::BaseComponent,
    keybind_component::KeybindComponent,
    nbt_component::{NbtComponent, NbtSource},
    score_component::ScoreComponent,
    selector_component::SelectorComponent,
    style::{Ansi, ChatFormatting, RenderStyle, Style},
    text_component::TextComponent,
    translatable_component::{PrimitiveOrComponent, TranslatableComponent},
};

/// A chat component, basically anything you can see in chat.
///
/// These are the six kinds of component that vanilla 1.21.4 has. A server
/// resolves the score, selector and NBT ones before it sends them, so those
/// are rare, but a client must still be able to read them.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum FormattedText {
    Text(TextComponent),
    Translatable(TranslatableComponent),
    Keybind(KeybindComponent),
    Score(ScoreComponent),
    Selector(SelectorComponent),
    Nbt(NbtComponent),
}

pub static DEFAULT_STYLE: LazyLock<Style> = LazyLock::new(|| Style {
    // network-safe: a constant, and white always has a color
    color: Some(ChatFormatting::White.try_into().unwrap()),
    ..Style::default()
});

/// A chat component
impl FormattedText {
    pub fn get_base_mut(&mut self) -> &mut BaseComponent {
        match self {
            Self::Text(c) => &mut c.base,
            Self::Translatable(c) => &mut c.base,
            Self::Keybind(c) => &mut c.base,
            Self::Score(c) => &mut c.base,
            Self::Selector(c) => &mut c.base,
            Self::Nbt(c) => &mut c.base,
        }
    }

    pub fn get_base(&self) -> &BaseComponent {
        match self {
            Self::Text(c) => &c.base,
            Self::Translatable(c) => &c.base,
            Self::Keybind(c) => &c.base,
            Self::Score(c) => &c.base,
            Self::Selector(c) => &c.base,
            Self::Nbt(c) => &c.base,
        }
    }

    /// Add a component as a sibling of this one
    fn append(&mut self, sibling: FormattedText) {
        self.get_base_mut().siblings.push(sibling);
    }

    /// Get the "separator" component from the json
    fn parse_separator(
        json: &serde_json::Value,
    ) -> Result<Option<FormattedText>, serde_json::Error> {
        if let Some(separator) = json.get("separator") {
            return Self::from_value(separator).map(Some);
        }
        Ok(None)
    }

    /// The "separator" component from the NBT. This is `None` if there is no
    /// such field, and `Some(None)` if there is one that is not a component.
    #[cfg(feature = "simdnbt")]
    fn parse_separator_nbt(nbt: &simdnbt::borrow::NbtCompound) -> Option<Option<FormattedText>> {
        use simdnbt::FromNbtTag;

        nbt.get("separator").map(FormattedText::from_nbt_tag)
    }

    /// Render all components into a single `String`, using your custom
    /// closures to drive styling, text transformation, and final cleanup.
    ///
    /// The closures get a [`RenderStyle`], which is the color and the
    /// decorations of a [`Style`].
    ///
    /// # Type parameters
    ///
    /// - `F`: `(running, new) -> (prefix, suffix)` for per-component styling
    /// - `S`: `&str -> String` for text tweaks (escaping, mapping, etc.)
    /// - `C`: `&final_running_style -> String` for any trailing cleanup
    ///
    /// # Arguments
    ///
    /// - `style_formatter`: how to open/close each component's style
    /// - `text_formatter`: how to turn raw text into output text
    /// - `cleanup_formatter`: emit after all components (e.g. reset codes)
    /// - `default_style`: where to reset when a component's `reset` is true
    ///
    /// # Example
    ///
    /// ```rust
    /// use azalea_chat::{FormattedText, DEFAULT_STYLE};
    /// use serde::de::Deserialize;
    ///
    /// let component = FormattedText::deserialize(&serde_json::json!({
    ///    "text": "Hello, world!",
    ///    "color": "red",
    /// })).unwrap();
    ///
    /// let ansi = component.to_custom_format(
    ///     |running, new| (running.compare_ansi(new), "".to_owned()),
    ///     |text| text.to_string(),
    ///     |style| {
    ///         if !style.is_empty() {
    ///             "\u{1b}[m".to_owned()
    ///         } else {
    ///             "".to_owned()
    ///         }
    ///     },
    ///     &DEFAULT_STYLE,
    /// );
    /// println!("{ansi}");
    /// ```
    pub fn to_custom_format<F, S, C>(
        &self,
        mut style_formatter: F,
        mut text_formatter: S,
        mut cleanup_formatter: C,
        default_style: &Style,
    ) -> String
    where
        F: FnMut(&RenderStyle, &RenderStyle) -> (String, String),
        S: FnMut(&str) -> String,
        C: FnMut(&RenderStyle) -> String,
    {
        let (mut output, running_style) =
            self.render(default_style.into(), |output, running, new, text| {
                let (formatted_style_prefix, formatted_style_suffix) =
                    style_formatter(running, new);
                let formatted_text = text_formatter(text);

                output.push_str(&formatted_style_prefix);
                output.push_str(&formatted_text);
                output.push_str(&formatted_style_suffix);
            });
        output.push_str(&cleanup_formatter(&running_style));

        output
    }

    /// Walks the component tree in the order it is displayed, and calls
    /// `write_text(output, running, new, text)` for every text in it that is
    /// not empty. `new` is the style of that text, merged with the styles of
    /// its parents and `default_style`. `running` is the style of the text
    /// written before it.
    ///
    /// Returns the output, and the style of the last text written.
    fn render<W>(&self, default_style: RenderStyle, mut write_text: W) -> (String, RenderStyle)
    where
        W: FnMut(&mut String, &RenderStyle, &RenderStyle, &str),
    {
        // One render budget covers the whole text.
        let _render = crate::translatable_component::Render::enter();
        let mut output = String::new();

        let mut running_style = RenderStyle::default();
        self.render_recursive(
            &mut output,
            &mut write_text,
            default_style,
            &mut running_style,
        );

        (output, running_style)
    }

    fn render_recursive<W>(
        &self,
        output: &mut String,
        write_text: &mut W,
        parent_style: RenderStyle,
        running_style: &mut RenderStyle,
    ) where
        W: FnMut(&mut String, &RenderStyle, &RenderStyle, &str),
    {
        // Only the color and the decorations are inherited here. They are
        // `Copy`, so no click or hover event is cloned for a descendant.
        let new_style = parent_style.merged_with(self.get_base().style().into());

        let mut append_text = |text: &str| {
            if !text.is_empty() {
                write_text(output, running_style, &new_style, text);

                *running_style = new_style;
            }
        };

        match &self {
            Self::Text(c) => {
                append_text(&c.text);
            }
            Self::Translatable(c) => match c.read() {
                Ok(c) => {
                    FormattedText::Text(c).render_recursive(
                        output,
                        write_text,
                        new_style,
                        running_style,
                    );
                }
                Err(_) => {
                    append_text(&c.key);
                }
            },
            Self::Keybind(c) => append_text(c.display_name()),
            Self::Selector(c) => append_text(&c.selector),
            // an unresolved score or NBT has no text of its own
            Self::Score(_) | Self::Nbt(_) => {}
        };

        for sibling in &self.get_base().siblings {
            sibling.render_recursive(output, write_text, new_style, running_style);
        }
    }

    /// Convert this component into an
    /// [ANSI string](https://en.wikipedia.org/wiki/ANSI_escape_code).
    ///
    /// This is the same as [`FormattedText::to_ansi`], but you can specify a
    /// default [`Style`] to use.
    pub fn to_ansi_with_custom_style(&self, default_style: &Style) -> String {
        let (mut output, running_style) =
            self.render(default_style.into(), |output, running, new, text| {
                // writing to a `String` does not fail
                let _ = running.write_ansi_diff(new, output);
                output.push_str(text);
            });
        if !running_style.is_empty() {
            output.push_str(Ansi::RESET);
        }

        output
    }

    /// Convert this component into an
    /// [ANSI string](https://en.wikipedia.org/wiki/ANSI_escape_code), so you
    /// can print it to your terminal and get styling.
    ///
    /// This is technically a shortcut for
    /// [`FormattedText::to_ansi_with_custom_style`] with a default [`Style`]
    /// colored white.
    ///
    /// If you don't want the result to be styled at all, use
    /// [`Self::to_string`](#method.fmt-1).
    ///
    /// # Examples
    ///
    /// ```rust
    /// use azalea_chat::FormattedText;
    /// use serde::de::Deserialize;
    ///
    /// let component = FormattedText::deserialize(&serde_json::json!({
    ///    "text": "Hello, world!",
    ///    "color": "red",
    /// })).unwrap();
    ///
    /// println!("{}", component.to_ansi());
    /// ```
    pub fn to_ansi(&self) -> String {
        self.to_ansi_with_custom_style(&DEFAULT_STYLE)
    }

    /// Similar to [`Self::to_ansi`] but renders the result as HTML instead.
    pub fn to_html(&self) -> String {
        let default_style = RenderStyle::from(&*DEFAULT_STYLE);
        // Every span is closed after its text, so it only needs the style
        // of that text (`new` is already merged with its parents). Merging
        // in the style of the text before it would leak, say, the bold of
        // one sibling into the next.
        let (output, _) = self.render(default_style, |output, _running, new, text| {
            output.push_str("<span style=\"");
            // writing to a `String` does not fail
            let _ = new.write_html_style(output);
            output.push_str("\">");
            for c in text.chars() {
                match c {
                    '&' => output.push_str("&amp;"),
                    '<' => output.push_str("&lt;"),
                    '>' => output.push_str("&gt;"),
                    '\n' => output.push_str("<br>"),
                    c => output.push(c),
                }
            }
            output.push_str("</span>");
        });

        output
    }
}

impl IntoIterator for FormattedText {
    type Item = FormattedText;
    type IntoIter = std::vec::IntoIter<Self::Item>;

    /// Recursively call the function for every component in this component
    fn into_iter(self) -> Self::IntoIter {
        let base = self.get_base();
        let siblings = base.siblings.clone();
        let mut v: Vec<FormattedText> = Vec::with_capacity(siblings.len() + 1);
        v.push(self);
        for sibling in siblings {
            v.extend(sibling);
        }

        v.into_iter()
    }
}

impl<'de> Deserialize<'de> for FormattedText {
    fn deserialize<D>(de: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let json: serde_json::Value = serde::Deserialize::deserialize(de)?;
        Self::from_value(&json).map_err(de::Error::custom)
    }
}

impl FormattedText {
    pub(crate) fn from_value(json: &serde_json::Value) -> Result<Self, serde_json::Error> {
        use serde::de::Error as _;

        let mut component: FormattedText;

        // if it's primitive, make it a text component
        if !json.is_array() && !json.is_object() {
            return Ok(FormattedText::Text(TextComponent::new(
                json.as_str().unwrap_or("").to_owned(),
            )));
        }
        // if it's an object, do things with { text } and stuff
        else if json.is_object() {
            if let Some(text) = json.get("text") {
                let text = text.as_str().unwrap_or("").to_owned();
                component = FormattedText::Text(TextComponent::new(text));
            } else if let Some(translate) = json.get("translate") {
                let translate = translate
                    .as_str()
                    .ok_or_else(|| serde_json::Error::custom("\"translate\" must be a string"))?
                    .into();
                let fallback = if let Some(fallback) = json.get("fallback") {
                    Some(
                        fallback
                            .as_str()
                            .ok_or_else(|| {
                                serde_json::Error::custom("\"fallback\" must be a string")
                            })?
                            .to_owned(),
                    )
                } else {
                    None
                };
                if let Some(with) = json.get("with") {
                    let with_array = with
                        .as_array()
                        .ok_or_else(|| serde_json::Error::custom("\"with\" must be an array"))?
                        .iter()
                        .map(|item| {
                            PrimitiveOrComponent::deserialize(item)
                                .map_err(serde_json::Error::custom)
                        })
                        .collect::<Result<Vec<PrimitiveOrComponent>, _>>()?;

                    component = FormattedText::Translatable(TranslatableComponent::with_fallback(
                        translate, fallback, with_array,
                    ));
                } else {
                    // if it doesn't have a "with", just have the with_array be
                    // empty
                    component = FormattedText::Translatable(TranslatableComponent::with_fallback(
                        translate,
                        fallback,
                        Vec::new(),
                    ));
                }
            } else if let Some(keybind) = json.get("keybind") {
                let keybind = keybind
                    .as_str()
                    .ok_or_else(|| serde_json::Error::custom("\"keybind\" must be a string"))?;
                component = FormattedText::Keybind(KeybindComponent::new(keybind));
            } else if let Some(score) = json.get("score") {
                let field = |name| {
                    score.get(name).and_then(|v| v.as_str()).ok_or_else(|| {
                        serde_json::Error::custom("A score component needs a name and an objective")
                    })
                };
                component =
                    FormattedText::Score(ScoreComponent::new(field("name")?, field("objective")?));
            } else if let Some(selector) = json.get("selector") {
                let selector = selector
                    .as_str()
                    .ok_or_else(|| serde_json::Error::custom("\"selector\" must be a string"))?;
                component = FormattedText::Selector(SelectorComponent::new(
                    selector,
                    FormattedText::parse_separator(json)?,
                ));
            } else if let Some(nbt) = json.get("nbt") {
                let nbt = nbt
                    .as_str()
                    .ok_or_else(|| serde_json::Error::custom("\"nbt\" must be a string"))?;
                let source = NbtSource::find(|key| json.get(key)?.as_str().map(str::to_owned))
                    .ok_or_else(|| {
                        serde_json::Error::custom(
                            "An nbt component needs an entity, a block or a storage",
                        )
                    })?;
                let mut nbt = NbtComponent::new(nbt, source);
                // A value that isn't a bool counts as false. Unwrapping it
                // would let a server's JSON component cause a panic.
                nbt.interpret = json
                    .get("interpret")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                // Vanilla reads this separator leniently. One that is not a
                // component is as if there was none.
                nbt.separator = FormattedText::parse_separator(json)
                    .ok()
                    .flatten()
                    .map(Box::new);
                component = FormattedText::Nbt(nbt);
            } else {
                return Err(serde_json::Error::custom(
                    format!("Don't know how to turn {json} into a FormattedText").as_str(),
                ));
            }
            if let Some(extra) = json.get("extra") {
                let Some(extra) = extra.as_array() else {
                    return Err(serde_json::Error::custom("Extra isn't an array"));
                };
                if extra.is_empty() {
                    return Err(serde_json::Error::custom(
                        "Unexpected empty array of components",
                    ));
                }
                for extra_component in extra {
                    let sibling = Self::from_value(extra_component)?;
                    component.append(sibling);
                }
            }

            let style = Style::deserialize(json);
            component.get_base_mut().set_style(style);

            return Ok(component);
        }
        // ok so it's not an object, if it's an array deserialize every item
        else if !json.is_array() {
            return Err(serde_json::Error::custom(
                format!("Don't know how to turn {json} into a FormattedText").as_str(),
            ));
        }
        let Some(json_array) = json.as_array() else {
            return Err(serde_json::Error::custom("Expected an array"));
        };
        // the first item in the array is the one that we're gonna return, the
        // others are siblings
        let Some((first, rest)) = json_array.split_first() else {
            return Ok(FormattedText::default());
        };
        let mut component = Self::from_value(first)?;
        for item in rest {
            component.append(Self::from_value(item)?);
        }
        Ok(component)
    }
}

#[cfg(feature = "simdnbt")]
impl simdnbt::Serialize for FormattedText {
    fn to_compound(self) -> simdnbt::owned::NbtCompound {
        component_compound(&self)
    }
}

/// The full (uncollapsed) compound form of a component, as vanilla 1.21.4
/// `ComponentSerialization.CODEC` writes it. The contents fields come first,
/// then `extra` (omitted when empty), then the style fields.
#[cfg(feature = "simdnbt")]
pub(crate) fn component_compound(component: &FormattedText) -> simdnbt::owned::NbtCompound {
    use simdnbt::Serialize;

    let mut compound = simdnbt::owned::NbtCompound::new();
    match component {
        FormattedText::Text(c) => {
            compound.insert("text", c.text.clone());
        }
        FormattedText::Translatable(c) => {
            compound.insert("translate", c.key.clone());
            if let Some(fallback) = &c.fallback {
                compound.insert("fallback", fallback.clone());
            }
            // TranslatableContents.adjustArgs: no args means no `with` field
            if !c.args.is_empty() {
                use simdnbt::ToNbtTag;
                compound.insert(
                    "with",
                    collect_nbt_list(
                        c.args
                            .iter()
                            .map(|a| match a {
                                PrimitiveOrComponent::Boolean(v) => (*v).to_nbt_tag(),
                                PrimitiveOrComponent::Short(v) => (*v).to_nbt_tag(),
                                PrimitiveOrComponent::Integer(v) => (*v).to_nbt_tag(),
                                PrimitiveOrComponent::Long(v) => (*v).to_nbt_tag(),
                                PrimitiveOrComponent::Float(v) => (*v).to_nbt_tag(),
                                PrimitiveOrComponent::Double(v) => (*v).to_nbt_tag(),
                                PrimitiveOrComponent::String(v) => {
                                    simdnbt::owned::NbtTag::String(v.as_str().into())
                                }
                                PrimitiveOrComponent::FormattedText(v) => v.to_vanilla_nbt_tag(),
                            })
                            .collect(),
                    ),
                );
            }
        }
        FormattedText::Keybind(c) => {
            compound.insert("keybind", c.keybind.clone());
        }
        FormattedText::Score(c) => {
            let mut score = simdnbt::owned::NbtCompound::new();
            score.insert("name", c.name.clone());
            score.insert("objective", c.objective.clone());
            compound.insert("score", simdnbt::owned::NbtTag::Compound(score));
        }
        FormattedText::Selector(c) => {
            compound.insert("selector", c.selector.clone());
            if let Some(separator) = &c.separator {
                compound.insert("separator", separator.to_vanilla_nbt_tag());
            }
        }
        FormattedText::Nbt(c) => {
            compound.insert("nbt", c.nbt.clone());
            // optional fields are left out when they have their default
            if c.interpret {
                compound.insert("interpret", true);
            }
            if let Some(separator) = &c.separator {
                compound.insert("separator", separator.to_vanilla_nbt_tag());
            }
            compound.insert(c.source.key(), c.source.value().to_owned());
        }
    }
    let base = component.get_base();
    if !base.siblings.is_empty() {
        compound.insert(
            "extra",
            collect_nbt_list(
                base.siblings
                    .iter()
                    .map(FormattedText::to_vanilla_nbt_tag)
                    .collect(),
            ),
        );
    }
    compound.extend(base.style().clone().to_compound());
    compound
}

/// Builds a list tag the way vanilla 1.21.4 `NbtOps.createList` does: bytes,
/// ints and longs become arrays, other homogeneous lists stay typed lists, and
/// a list that starts with a compound or mixes types wraps every element that
/// is not a plain compound in `{"": element}`.
#[cfg(feature = "simdnbt")]
pub(crate) fn collect_nbt_list(tags: Vec<simdnbt::owned::NbtTag>) -> simdnbt::owned::NbtTag {
    use simdnbt::owned::{NbtCompound, NbtList, NbtTag};

    fn wrap_if_needed(tag: NbtTag) -> NbtCompound {
        match tag {
            NbtTag::Compound(c) if !(c.len() == 1 && c.get("").is_some()) => c,
            other => {
                let mut c = NbtCompound::new();
                c.insert("", other);
                c
            }
        }
    }
    let Some(first) = tags.first() else {
        return NbtTag::List(NbtList::Empty);
    };
    let first_id = first.id();
    let homogeneous = tags.iter().all(|t| t.id() == first_id);
    if matches!(first, NbtTag::Compound(_)) || !homogeneous {
        return NbtTag::List(NbtList::Compound(
            tags.into_iter().map(wrap_if_needed).collect(),
        ));
    }
    // `homogeneous` above checked that every tag has the type of `first`, so
    // the expects hold.
    match first {
        NbtTag::Byte(_) => NbtTag::ByteArray(
            tags.into_iter()
                .map(|t| t.into_byte().expect("homogeneous") as u8) // network-safe: homogeneous
                .collect(),
        ),
        NbtTag::Int(_) => NbtTag::IntArray(
            tags.into_iter()
                .map(|t| t.into_int().expect("homogeneous")) // network-safe: homogeneous
                .collect(),
        ),
        NbtTag::Long(_) => NbtTag::LongArray(
            tags.into_iter()
                .map(|t| t.into_long().expect("homogeneous")) // network-safe: homogeneous
                .collect(),
        ),
        _ => NbtTag::List(NbtList::from(tags)),
    }
}

#[cfg(feature = "simdnbt")]
impl FormattedText {
    /// The tag vanilla 1.21.4 writes for this component. Literal text with no
    /// style and no siblings is a plain string
    /// (`Component.tryCollapseToString`). Anything else is the full compound.
    pub fn to_vanilla_nbt_tag(&self) -> simdnbt::owned::NbtTag {
        if let FormattedText::Text(c) = self
            && c.base.siblings.is_empty()
            && c.base.style().is_unstyled()
        {
            return simdnbt::owned::NbtTag::String(c.text.as_str().into());
        }
        simdnbt::owned::NbtTag::Compound(component_compound(self))
    }
}

#[cfg(feature = "simdnbt")]
impl simdnbt::FromNbtTag for FormattedText {
    fn from_nbt_tag(tag: simdnbt::borrow::NbtTag) -> Option<Self> {
        // if it's a string, return a text component with that string
        if let Some(string) = tag.string() {
            Some(FormattedText::from_nbt_string(string))
        }
        // if it's a compound, make it do things with { text } and stuff
        // simdnbt::borrow::NbtTag::Compound(compound) => {
        else if let Some(compound) = tag.compound() {
            FormattedText::from_nbt_compound(compound)
        }
        // ok so it's not a compound, if it's a list deserialize every item
        else if let Some(list) = tag.list() {
            FormattedText::from_nbt_list(list)
        } else {
            Some(FormattedText::Text(TextComponent::new("".to_owned())))
        }
    }
}

#[cfg(feature = "simdnbt")]
impl FormattedText {
    fn from_nbt_string(s: &simdnbt::Mutf8Str) -> Self {
        FormattedText::from(s)
    }
    /// The components in a list tag, one for each element. An empty list has
    /// none. This is `None` if an element is not a component.
    fn nbt_list_components(list: simdnbt::borrow::NbtList) -> Option<Vec<FormattedText>> {
        use tracing::debug;

        if let Some(compounds) = list.compounds() {
            compounds
                .into_iter()
                .map(FormattedText::from_nbt_compound)
                .collect()
        } else if let Some(strings) = list.strings() {
            Some(strings.iter().map(|&s| FormattedText::from(s)).collect())
        } else if let Some(lists) = list.lists() {
            lists
                .into_iter()
                .map(FormattedText::from_nbt_list)
                .collect()
        } else if list.empty() {
            Some(Vec::new())
        } else {
            debug!("couldn't parse {list:?} as a list of FormattedText");
            None
        }
    }

    /// The component a list tag is: its first element, with the others as
    /// siblings.
    fn from_nbt_list(list: simdnbt::borrow::NbtList) -> Option<FormattedText> {
        let mut components = FormattedText::nbt_list_components(list)?.into_iter();
        // An empty list is an empty component, like `[]` is in JSON. Vanilla
        // rejects it, but failing the whole packet for it gains nothing.
        let Some(mut component) = components.next() else {
            return Some(FormattedText::default());
        };
        component.get_base_mut().siblings.extend(components);
        Some(component)
    }

    pub fn from_nbt_compound(compound: simdnbt::borrow::NbtCompound) -> Option<Self> {
        use simdnbt::{Deserialize, FromNbtTag};
        use tracing::{trace, warn};

        let mut component: FormattedText;

        if let Some(text) = compound.get("text") {
            let text = text.string().unwrap_or_default().to_string();
            component = FormattedText::Text(TextComponent::new(text));
        } else if let Some(translate) = compound.get("translate") {
            let translate = translate.string()?.into();
            // TranslatableContents.CODEC reads this with
            // lenientOptionalFieldOf("fallback").
            let fallback = compound.string("fallback").map(|s| s.to_string());
            if let Some(with) = compound.get("with") {
                let mut with_array = Vec::new();
                // NbtOps writes lists of ints, bytes and longs as array tags
                if let Some(ints) = with.int_array() {
                    with_array.extend(ints.into_iter().map(PrimitiveOrComponent::Integer));
                } else if let Some(bytes) = with.byte_array() {
                    with_array.extend(bytes.iter().map(|&b| PrimitiveOrComponent::Boolean(b != 0)));
                } else if let Some(longs) = with.long_array() {
                    with_array.extend(longs.into_iter().map(PrimitiveOrComponent::Long));
                } else {
                    let with_list = with.list()?;
                    if with_list.empty() {
                    } else if let Some(with) = with_list.strings() {
                        for item in with {
                            with_array.push(PrimitiveOrComponent::String(item.to_string()));
                        }
                    } else if let Some(with) = with_list.ints() {
                        for item in with {
                            with_array.push(PrimitiveOrComponent::Integer(item));
                        }
                    } else if let Some(with) = with_list.longs() {
                        for item in with {
                            with_array.push(PrimitiveOrComponent::Long(item));
                        }
                    // ARG_CODEC reads every primitive. NbtOps writes a
                    // homogeneous list of shorts, floats or doubles as a
                    // typed list. Bytes become an array, handled above.
                    } else if let Some(with) = with_list.shorts() {
                        with_array.extend(with.into_iter().map(PrimitiveOrComponent::Short));
                    } else if let Some(with) = with_list.floats() {
                        with_array.extend(with.into_iter().map(PrimitiveOrComponent::Float));
                    } else if let Some(with) = with_list.doubles() {
                        with_array.extend(with.into_iter().map(PrimitiveOrComponent::Double));
                    } else if let Some(with) = with_list.bytes() {
                        with_array
                            .extend(with.iter().map(|&b| PrimitiveOrComponent::Boolean(b != 0)));
                    } else if let Some(with) = with_list.compounds() {
                        for item in with {
                            // if it's a string component with no styling and no
                            // siblings, just add a string to with_array.
                            // otherwise, add the component to the array
                            if let Some(primitive) = item.get("") {
                                // minecraft does this sometimes, for example
                                // for the /give system messages
                                if let Some(b) = primitive.byte() {
                                    // interpreted as boolean
                                    with_array.push(PrimitiveOrComponent::Boolean(b != 0));
                                } else if let Some(s) = primitive.short() {
                                    with_array.push(PrimitiveOrComponent::Short(s));
                                } else if let Some(i) = primitive.int() {
                                    with_array.push(PrimitiveOrComponent::Integer(i));
                                } else if let Some(l) = primitive.long() {
                                    with_array.push(PrimitiveOrComponent::Long(l));
                                } else if let Some(f) = primitive.float() {
                                    with_array.push(PrimitiveOrComponent::Float(f));
                                } else if let Some(d) = primitive.double() {
                                    with_array.push(PrimitiveOrComponent::Double(d));
                                } else if let Some(s) = primitive.string() {
                                    with_array.push(PrimitiveOrComponent::String(s.to_string()));
                                } else {
                                    warn!(
                                        "couldn't parse {item:?} as FormattedText because it has a disallowed primitive"
                                    );
                                    with_array.push(PrimitiveOrComponent::String("?".to_owned()));
                                }
                            } else if let Some(c) = FormattedText::from_nbt_compound(item) {
                                // Parse each item once. Parsing it again here
                                // would make a translate/with chain of depth d
                                // cost 2^d parses.
                                match c {
                                    FormattedText::Text(text_component)
                                        if text_component.base.siblings.is_empty()
                                            && text_component.base.style().is_unstyled() =>
                                    {
                                        with_array.push(PrimitiveOrComponent::String(
                                            text_component.text,
                                        ));
                                    }
                                    c => with_array.push(PrimitiveOrComponent::FormattedText(c)),
                                }
                            } else {
                                warn!("couldn't parse {item:?} as FormattedText");
                                with_array.push(PrimitiveOrComponent::String("?".to_owned()));
                            }
                        }
                    } else if let Some(with) = with_list.lists() {
                        // an argument can be a component in its list form
                        for item in with {
                            with_array.push(PrimitiveOrComponent::FormattedText(
                                FormattedText::from_nbt_list(item)?,
                            ));
                        }
                    } else {
                        warn!(
                            "couldn't parse {with:?} as FormattedText because it's not a list of compounds"
                        );
                        return None;
                    }
                }
                component = FormattedText::Translatable(TranslatableComponent::with_fallback(
                    translate, fallback, with_array,
                ));
            } else {
                // if it doesn't have a "with", just have the with_array be
                // empty
                component = FormattedText::Translatable(TranslatableComponent::with_fallback(
                    translate,
                    fallback,
                    Vec::new(),
                ));
            }
        } else if let Some(keybind) = compound.string("keybind") {
            component = FormattedText::Keybind(KeybindComponent::new(keybind.to_string()));
        } else if let Some(score) = compound.compound("score") {
            let (Some(name), Some(objective)) = (score.string("name"), score.string("objective"))
            else {
                trace!("A score component needs a name and an objective");
                return None;
            };
            component =
                FormattedText::Score(ScoreComponent::new(name.to_string(), objective.to_string()));
        } else if let Some(selector) = compound.string("selector") {
            // SelectorContents.CODEC reads the separator with optionalFieldOf,
            // so one that is not a component is an error.
            let separator = match FormattedText::parse_separator_nbt(&compound) {
                Some(separator) => Some(separator?),
                None => None,
            };
            component =
                FormattedText::Selector(SelectorComponent::new(selector.to_string(), separator));
        } else if let Some(nbt) = compound.string("nbt") {
            let Some(source) = NbtSource::find(|key| compound.string(key).map(|s| s.to_string()))
            else {
                trace!("An nbt component needs an entity, a block or a storage");
                return None;
            };
            let mut nbt = NbtComponent::new(nbt.to_string(), source);
            nbt.interpret = compound
                .get("interpret")
                .is_some_and(|v| v.byte().unwrap_or_default() != 0);
            // NbtContents.CODEC reads the separator with
            // lenientOptionalFieldOf, so one that is not a component is as if
            // there was none.
            nbt.separator = FormattedText::parse_separator_nbt(&compound)
                .flatten()
                .map(Box::new);
            component = FormattedText::Nbt(nbt);
        } else if let Some(tag) = compound.get("") {
            return FormattedText::from_nbt_tag(tag);
        } else {
            trace!("couldn't parse {compound:?} as FormattedText");
            return None;
        }
        if let Some(extra) = compound.get("extra") {
            // if it's a list, every item is a sibling
            if let Some(items) = extra.list() {
                let siblings = FormattedText::nbt_list_components(items)?;
                component.get_base_mut().siblings.extend(siblings);
            } else {
                component.append(FormattedText::from_nbt_tag(extra)?);
            }
        }

        let base_style = Style::from_compound(compound).ok()?;
        // Merging a style that sets nothing changes nothing, and skipping it
        // leaves a component with no style fields without an allocated style.
        if !base_style.is_unstyled() {
            let new_style = component.get_base_mut().style_mut();
            // Merge by value. Cloning the hover event at every level of a
            // nested chain is quadratic.
            *new_style = std::mem::take(new_style).merged_with_owned(base_style);
        }

        Some(component)
    }
}

#[cfg(feature = "simdnbt")]
impl From<&simdnbt::Mutf8Str> for FormattedText {
    fn from(s: &simdnbt::Mutf8Str) -> Self {
        FormattedText::Text(TextComponent::new(s.to_string()))
    }
}

#[cfg(all(feature = "azalea-buf", feature = "simdnbt"))]
impl AzBuf for FormattedText {
    const MIN_ENCODED_SIZE: usize = 1; // the NBT type id

    fn azalea_read(buf: &mut Cursor<&[u8]>) -> Result<Self, BufReadError> {
        use simdnbt::FromNbtTag;
        use tracing::trace;

        azalea_buf::nbt::check_network_nbt(buf)?;
        let nbt = simdnbt::borrow::read_optional_tag(buf)?;
        trace!(
            "Reading NBT for FormattedText: {:?}",
            nbt.as_ref().map(|n| n.as_tag().to_owned())
        );
        match nbt {
            Some(nbt) => FormattedText::from_nbt_tag(nbt.as_tag()).ok_or(BufReadError::Custom(
                "couldn't convert nbt to chat message".into(),
            )),
            _ => Ok(FormattedText::default()),
        }
    }
    fn azalea_write(&self, buf: &mut impl Write) -> io::Result<()> {
        let mut out = Vec::new();
        self.to_vanilla_nbt_tag().write(&mut out);
        buf.write_all(&out)
    }
}

impl From<String> for FormattedText {
    fn from(s: String) -> Self {
        FormattedText::Text(TextComponent {
            text: s,
            base: BaseComponent::default(),
        })
    }
}
impl From<&str> for FormattedText {
    fn from(s: &str) -> Self {
        Self::from(s.to_owned())
    }
}

impl Display for FormattedText {
    /// Render the text in the component but without any formatting/styling.
    ///
    /// If you want the text to be styled, consider using [`Self::to_ansi`] or
    /// [`Self::to_html`].
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // One render budget covers the whole text.
        let _render = crate::translatable_component::Render::enter();
        match self {
            FormattedText::Text(c) => c.fmt(f),
            FormattedText::Translatable(c) => c.fmt(f),
            FormattedText::Keybind(c) => c.fmt(f),
            FormattedText::Score(c) => c.fmt(f),
            FormattedText::Selector(c) => c.fmt(f),
            FormattedText::Nbt(c) => c.fmt(f),
        }
    }
}

/// Writes `text`, then every sibling in `base`, with no styling. This is the
/// `Display` of a component whose own text is `text`.
pub(crate) fn fmt_with_siblings(
    f: &mut fmt::Formatter<'_>,
    text: &str,
    base: &BaseComponent,
) -> fmt::Result {
    // One render budget covers the text and all its siblings.
    let _render = crate::translatable_component::Render::enter();
    f.write_str(text)?;
    for sibling in &base.siblings {
        sibling.fmt(f)?;
    }
    Ok(())
}

impl Default for FormattedText {
    fn default() -> Self {
        FormattedText::Text(TextComponent::default())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;
    use crate::style::{Ansi, TextColor};

    // Found by fuzzing. NbtOps writes a homogeneous list of shorts, floats or
    // doubles as a typed list, and such `with` lists used to not read back.
    // A component with such an argument, or nested in one, lost it on a
    // round trip. Vanilla's ARG_CODEC reads every primitive in the list.
    #[cfg(feature = "azalea-buf")]
    #[test]
    fn primitive_translate_args_round_trip() {
        use azalea_buf::AzBuf;
        for args in [
            vec![PrimitiveOrComponent::Float(0.)],
            vec![
                PrimitiveOrComponent::Short(256),
                PrimitiveOrComponent::Short(-1),
            ],
            vec![PrimitiveOrComponent::Double(1.5)],
            vec![PrimitiveOrComponent::Boolean(true)],
            vec![PrimitiveOrComponent::Integer(3)],
            vec![PrimitiveOrComponent::Long(7)],
            vec![
                PrimitiveOrComponent::String("a".to_owned()),
                PrimitiveOrComponent::FormattedText(FormattedText::Translatable(
                    TranslatableComponent::new(
                        "chat.square_brackets".to_owned(),
                        vec![PrimitiveOrComponent::Float(8.)],
                    ),
                )),
            ],
        ] {
            let text = FormattedText::Translatable(TranslatableComponent::new(
                "multiplayer.player.joined".to_owned(),
                args,
            ));
            let mut bytes = Vec::new();
            text.azalea_write(&mut bytes).unwrap();
            let back = FormattedText::azalea_read(&mut std::io::Cursor::new(&bytes[..]))
                .unwrap_or_else(|e| panic!("{text:?}: {e}"));
            assert_eq!(back, text);
        }
    }

    #[test]
    fn deserialize_translation() {
        let j: Value =
            serde_json::from_str(r#"{"translate": "translation.test.args", "with": ["a", "b"]}"#)
                .unwrap();
        let component = FormattedText::deserialize(&j).unwrap();
        assert_eq!(
            component,
            FormattedText::Translatable(TranslatableComponent::new(
                "translation.test.args".to_owned(),
                vec![
                    PrimitiveOrComponent::String("a".to_owned()),
                    PrimitiveOrComponent::String("b".to_owned())
                ]
            ))
        );
    }

    #[test]
    fn deserialize_translation_invalid_arguments() {
        let j: Value =
            serde_json::from_str(r#"{"translate": "translation.test.args", "with": {}}"#).unwrap();
        assert!(FormattedText::deserialize(&j).is_err());
    }

    #[test]
    fn deserialize_translation_fallback() {
        let j: Value = serde_json::from_str(r#"{"translate": "translation.test.undefined", "fallback": "fallback: %s", "with": ["a"]}"#).unwrap();
        let component = FormattedText::deserialize(&j).unwrap();
        assert_eq!(
            component,
            FormattedText::Translatable(TranslatableComponent::with_fallback(
                "translation.test.undefined".to_owned(),
                Some("fallback: %s".to_owned()),
                vec![PrimitiveOrComponent::String("a".to_owned())]
            ))
        );
    }

    #[test]
    fn deserialize_translation_invalid_fallback() {
        let j: Value = serde_json::from_str(
            r#"{"translate": "translation.test.undefined", "fallback": {"text": "invalid"}}"#,
        )
        .unwrap();
        assert!(FormattedText::deserialize(&j).is_err());
    }
    #[test]
    fn deserialize_translation_primitive_args() {
        let j: Value = serde_json::from_str(
            r#"{"translate":"commands.list.players", "with": [1, 65536, "<players>", {"text": "unused", "color": "red"}]}"#,
        )
        .unwrap();
        assert_eq!(
            FormattedText::deserialize(&j).unwrap(),
            FormattedText::Translatable(TranslatableComponent::new(
                "commands.list.players".to_owned(),
                vec![
                    PrimitiveOrComponent::Short(1),
                    PrimitiveOrComponent::Integer(65536),
                    PrimitiveOrComponent::String("<players>".to_owned()),
                    PrimitiveOrComponent::FormattedText(FormattedText::Text(
                        TextComponent::new("unused")
                            .with_style(Style::new().color(Some(TextColor::parse("red").unwrap())))
                    ))
                ]
            ))
        );
    }

    #[test]
    fn json_nbt_component_with_a_non_bool_interpret_is_an_error() {
        // This used to unwrap an Err and panic. An nbt component with no
        // source is an error, and with one the interpret counts as false.
        let j = serde_json::json!({"nbt": "a", "interpret": 5});
        assert!(FormattedText::deserialize(&j).is_err());
        let j = serde_json::json!({"nbt": "a", "interpret": 5, "entity": "@s"});
        let FormattedText::Nbt(c) = FormattedText::deserialize(&j).unwrap() else {
            panic!("not an nbt component");
        };
        assert!(!c.interpret);
        let j = serde_json::json!(["a", {"text": "b"}]);
        assert_eq!(FormattedText::deserialize(&j).unwrap().to_string(), "ab");
        let j = serde_json::json!([]);
        assert_eq!(
            FormattedText::deserialize(&j).unwrap(),
            FormattedText::default()
        );
    }

    /// One of each kind of component that used to fail to read, with a style
    /// and a sibling.
    fn other_components() -> Vec<(serde_json::Value, FormattedText, &'static str)> {
        let finish = |mut c: FormattedText| {
            c.get_base_mut().style_mut().bold = Some(true);
            c.append(FormattedText::from("!"));
            c
        };
        vec![
            (
                serde_json::json!({"keybind": "key.jump", "extra": ["!"], "bold": true}),
                finish(KeybindComponent::new("key.jump").into()),
                // the translated name of the action
                "Jump!",
            ),
            (
                serde_json::json!({
                    "score": {"name": "@s", "objective": "kills"},
                    "extra": ["!"],
                    "bold": true
                }),
                finish(ScoreComponent::new("@s", "kills").into()),
                "!",
            ),
            (
                serde_json::json!({
                    "selector": "@a[distance=..5]",
                    "separator": {"text": "; ", "color": "gray"},
                    "extra": ["!"],
                    "bold": true
                }),
                finish(
                    SelectorComponent::new(
                        "@a[distance=..5]",
                        Some(FormattedText::Text(
                            TextComponent::new("; ")
                                .with_style(Style::new().color(TextColor::parse("gray"))),
                        )),
                    )
                    .into(),
                ),
                "@a[distance=..5]!",
            ),
            (
                serde_json::json!({
                    "nbt": "Inventory[0].id",
                    "interpret": true,
                    "separator": ", ",
                    "entity": "@s",
                    "extra": ["!"],
                    "bold": true
                }),
                finish({
                    let mut c =
                        NbtComponent::new("Inventory[0].id", NbtSource::Entity("@s".to_owned()));
                    c.interpret = true;
                    c.separator = Some(Box::new(FormattedText::from(", ")));
                    c.into()
                }),
                "!",
            ),
            (
                serde_json::json!({
                    "nbt": "Items",
                    "block": "~ ~1 ~",
                    "extra": ["!"],
                    "bold": true
                }),
                finish(NbtComponent::new("Items", NbtSource::Block("~ ~1 ~".to_owned())).into()),
                "!",
            ),
            (
                serde_json::json!({
                    "nbt": "a.b",
                    "storage": "minecraft:foo",
                    "extra": ["!"],
                    "bold": true
                }),
                finish(
                    NbtComponent::new("a.b", NbtSource::Storage("minecraft:foo".to_owned())).into(),
                ),
                "!",
            ),
        ]
    }

    /// Keybind, score, selector and nbt components in JSON used to be errors
    /// ("aren't yet supported").
    #[test]
    fn json_keybind_score_selector_and_nbt_components() {
        for (json, component, plain) in other_components() {
            let read = FormattedText::deserialize(&json).unwrap_or_else(|e| panic!("{json}: {e}"));
            assert_eq!(read, component, "{json}");
            assert_eq!(read.to_string(), plain, "{json}");
            // and they are written back as they were
            assert_eq!(serde_json::to_value(&read).unwrap(), json);
        }

        // a keybind with no translation is shown as it is
        let c = FormattedText::deserialize(&serde_json::json!({"keybind": "key.unknown.x"}));
        assert_eq!(c.unwrap().to_string(), "key.unknown.x");

        // malformed ones are still errors
        for json in [
            serde_json::json!({"keybind": 5}),
            serde_json::json!({"score": {"name": "a"}}),
            serde_json::json!({"score": "a"}),
            serde_json::json!({"selector": {}}),
            serde_json::json!({"selector": "@a", "separator": {"oops": 1}}),
            serde_json::json!({"nbt": "a"}),
            serde_json::json!({"nbt": "a", "entity": 5}),
            serde_json::json!({"object": "atlas"}),
        ] {
            assert!(FormattedText::deserialize(&json).is_err(), "{json}");
        }
        // vanilla reads the separator of an nbt component leniently
        let json = serde_json::json!({"nbt": "a", "block": "0 0 0", "separator": {"oops": 1}});
        let FormattedText::Nbt(c) = FormattedText::deserialize(&json).unwrap() else {
            panic!("not an nbt component");
        };
        assert_eq!(c.separator, None);
    }

    /// The styled text of these components. A keybind and a selector have
    /// text, and an unresolved score or NBT has none.
    #[test]
    fn rendering_keybind_score_selector_and_nbt_components() {
        let json = serde_json::json!({"text": "[", "extra": [
            {"keybind": "key.jump", "color": "red"},
            {"score": {"name": "a", "objective": "b"}},
            {"selector": "@p", "bold": true},
            {"nbt": "a", "storage": "b:c"},
            "]"
        ]});
        let c = FormattedText::deserialize(&json).unwrap();
        assert_eq!(c.to_string(), "[Jump@p]");
        assert_eq!(
            c.to_ansi(),
            format!(
                "{WHITE}[{RED}Jump{BOLD}{WHITE}@p{RESET}{WHITE}]{RESET}",
                WHITE = Ansi::rgb(ChatFormatting::White.color().unwrap()),
                RED = Ansi::rgb(ChatFormatting::Red.color().unwrap()),
                BOLD = Ansi::BOLD,
                RESET = Ansi::RESET,
            )
        );
        // as a translation argument, and as the sibling of one
        let json = serde_json::json!({
            "translate": "chat.square_brackets",
            "with": [{"keybind": "key.jump"}],
            "extra": [{"selector": "@e"}]
        });
        let c = FormattedText::deserialize(&json).unwrap();
        assert_eq!(c.to_string(), "[Jump]@e");
        let json = serde_json::json!({"text": "a", "extra": [json]});
        assert_eq!(
            FormattedText::deserialize(&json).unwrap().to_string(),
            "a[Jump]@e"
        );
    }

    #[test]
    fn test_translatable_with_color_inheritance() {
        let json = serde_json::json!({
            "translate": "advancements.story.smelt_iron.title",
            "color": "green",
            "with": [{"text": "Acquire Hardware"}]
        });
        let component = FormattedText::deserialize(&json).unwrap();
        let ansi = component.to_ansi();
        assert!(ansi.contains("\u{1b}[38;2;85;255;85m"));
    }

    /// Every span of `to_html` has the style of its own text. It used to be
    /// merged with the style of the text before it, so one bold sibling made
    /// the next one bold.
    #[test]
    fn html_does_not_leak_style_into_the_next_sibling() {
        let json = serde_json::json!({"text": "", "extra": [
            {"text": "a", "bold": true, "underlined": true, "color": "red"},
            {"text": "b"},
            {"text": "c", "underlined": true, "strikethrough": true}
        ]});
        assert_eq!(
            FormattedText::deserialize(&json).unwrap().to_html(),
            concat!(
                "<span style=\"color:#FF5555;font-weight:bold;text-decoration:underline;\">a</span>",
                "<span style=\"color:#FFFFFF;\">b</span>",
                "<span style=\"color:#FFFFFF;text-decoration:underline line-through;\">c</span>",
            )
        );
        // a child still has the style of its parent
        let json = serde_json::json!({"text": "a", "italic": true, "extra": [{"text": "b"}]});
        assert_eq!(
            FormattedText::deserialize(&json).unwrap().to_html(),
            concat!(
                "<span style=\"color:#FFFFFF;font-style:italic;\">a</span>",
                "<span style=\"color:#FFFFFF;font-style:italic;\">b</span>",
            )
        );
    }

    /// Three levels of components. The color and the decorations come down
    /// from every parent, a child can turn one off, and the text after a
    /// child is back in the style of its own parents.
    #[test]
    fn nested_styles_are_inherited_and_reset() {
        let json = serde_json::json!({
            "text": "a",
            "color": "red",
            "bold": true,
            "insertion": "not a look",
            "hoverEvent": {"action": "show_text", "contents": {"text": "hover", "italic": true}},
            "extra": [
                {"text": "b", "italic": true, "extra": [
                    {"text": "c", "bold": false, "color": "#00ff00", "extra": [
                        {"text": "d", "underlined": true}
                    ]},
                    {"text": "e"}
                ]},
                {"text": "f"},
                // no text, so its style is never the running one
                {"text": "", "obfuscated": true},
                {"text": "g", "color": "red"}
            ]
        });
        let c = FormattedText::deserialize(&json).unwrap();
        assert_eq!(c.to_string(), "abcdefg");
        assert_eq!(
            c.to_ansi(),
            format!(
                "{BOLD}{RED}a{ITALIC}b{RESET}{ITALIC}{GREEN}c{UNDERLINED}d\
                 {RESET}{BOLD}{ITALIC}{RED}e{RESET}{BOLD}{RED}fg{RESET}",
                BOLD = Ansi::BOLD,
                ITALIC = Ansi::ITALIC,
                UNDERLINED = Ansi::UNDERLINED,
                RESET = Ansi::RESET,
                RED = Ansi::rgb(ChatFormatting::Red.color().unwrap()),
                GREEN = Ansi::rgb(0x00ff00),
            )
        );
        assert_eq!(
            c.to_html(),
            concat!(
                "<span style=\"color:#FF5555;font-weight:bold;\">a</span>",
                "<span style=\"color:#FF5555;font-weight:bold;font-style:italic;\">b</span>",
                "<span style=\"color:#00FF00;font-weight:normal;font-style:italic;\">c</span>",
                "<span style=\"color:#00FF00;font-weight:normal;font-style:italic;",
                "text-decoration:underline;\">d</span>",
                "<span style=\"color:#FF5555;font-weight:bold;font-style:italic;\">e</span>",
                "<span style=\"color:#FF5555;font-weight:bold;\">f</span>",
                "<span style=\"color:#FF5555;font-weight:bold;\">g</span>",
            )
        );

        // the default style is under all of it
        assert_eq!(
            FormattedText::deserialize(&serde_json::json!({"text": "a", "extra": [
                {"text": "b", "bold": false},
                {"text": "c", "color": "red"}
            ]}))
            .unwrap()
            .to_ansi_with_custom_style(&Style::default().bold(true).underlined(true)),
            format!(
                "{BOLD}{UNDERLINED}a{RESET}{UNDERLINED}b{BOLD}{RED}c{RESET}",
                BOLD = Ansi::BOLD,
                UNDERLINED = Ansi::UNDERLINED,
                RESET = Ansi::RESET,
                RED = Ansi::rgb(ChatFormatting::Red.color().unwrap()),
            )
        );

        // the text of a translation has the style of the translation
        let json = serde_json::json!({
            "text": "",
            "italic": true,
            "extra": [{
                "translate": "chat.square_brackets",
                "color": "green",
                "bold": true,
                "with": [{"text": "x", "color": "red", "bold": false}],
                "extra": [{"text": "y", "italic": false}]
            }]
        });
        let c = FormattedText::deserialize(&json).unwrap();
        assert_eq!(
            c.to_ansi(),
            format!(
                "{BOLD}{ITALIC}{GREEN}[x]{RESET}{BOLD}{GREEN}y{RESET}",
                BOLD = Ansi::BOLD,
                ITALIC = Ansi::ITALIC,
                RESET = Ansi::RESET,
                GREEN = Ansi::rgb(ChatFormatting::Green.color().unwrap()),
            )
        );
        let span = "<span style=\"color:#55FF55;font-weight:bold;font-style:italic;\">";
        assert_eq!(
            c.to_html(),
            format!(
                "{span}[</span>{span}x</span>{span}]</span>\
                 <span style=\"color:#55FF55;font-weight:bold;font-style:normal;\">y</span>"
            )
        );
    }

    /// The closures of `to_custom_format` get the style of the text written
    /// before and the style of the text, as the color and the decorations.
    #[test]
    fn custom_format_gets_the_running_and_the_new_style() {
        let json = serde_json::json!({
            "text": "a",
            "color": "red",
            "insertion": "not a look",
            "extra": [{"text": "b", "bold": true}, {"text": "", "bold": false}, "c"]
        });
        let c = FormattedText::deserialize(&json).unwrap();
        let mut seen = Vec::new();
        let formatted = c.to_custom_format(
            |running, new| {
                seen.push((*running, *new));
                ("<".to_owned(), ">".to_owned())
            },
            |text| text.to_uppercase(),
            |last| format!("|{:?}", last.bold),
            &Style::default().italic(true),
        );
        assert_eq!(formatted, "<A><B><C>|None");

        let red = RenderStyle {
            color: ChatFormatting::Red.color(),
            italic: Some(true),
            ..RenderStyle::default()
        };
        let red_bold = RenderStyle {
            bold: Some(true),
            ..red
        };
        assert_eq!(
            seen,
            [
                (RenderStyle::default(), red),
                (red, red_bold),
                (red_bold, red)
            ]
        );
    }

    #[cfg(all(feature = "azalea-buf", feature = "simdnbt"))]
    fn round_trip(c: &FormattedText) -> (Vec<u8>, FormattedText) {
        let mut buf = Vec::new();
        c.azalea_write(&mut buf).unwrap();
        let back = FormattedText::azalea_read(&mut Cursor::new(&buf[..])).unwrap();
        (buf, back)
    }

    /// Keybind, score, selector and nbt components used to fail the read of
    /// the whole packet they were in.
    #[cfg(all(feature = "azalea-buf", feature = "simdnbt"))]
    #[test]
    fn nbt_keybind_score_selector_and_nbt_components_round_trip() {
        for (json, component, _) in other_components() {
            let (buf, back) = round_trip(&component);
            assert_eq!(buf[0], 10, "{json}: a compound tag");
            assert_eq!(back, component, "{json}");
        }

        // nested: as a sibling, as a translation argument and in a hover
        let mut parent = TextComponent::new("a");
        parent.base.style_mut().hover_event = Some(crate::hover_event::HoverEvent::ShowText {
            value: Box::new(KeybindComponent::new("key.use").into()),
        });
        for (_, component, _) in other_components() {
            parent.base.siblings.push(component.clone());
            parent
                .base
                .siblings
                .push(FormattedText::Translatable(TranslatableComponent::new(
                    "chat.square_brackets".to_owned(),
                    vec![PrimitiveOrComponent::FormattedText(component)],
                )));
        }
        let parent = FormattedText::Text(parent);
        let (_, back) = round_trip(&parent);
        assert_eq!(back, parent);
    }

    /// Reads a component from network NBT made of the tag `id` and `payload`.
    #[cfg(all(feature = "azalea-buf", feature = "simdnbt"))]
    fn read_tag(id: u8, payload: &[u8]) -> Result<FormattedText, BufReadError> {
        let mut buf = vec![id];
        buf.extend_from_slice(payload);
        FormattedText::azalea_read(&mut Cursor::new(&buf[..]))
    }

    /// The payload of a compound with these fields. A field is its tag id,
    /// its name and its payload.
    #[cfg(all(feature = "azalea-buf", feature = "simdnbt"))]
    fn compound_payload(fields: &[(u8, &str, &[u8])]) -> Vec<u8> {
        let mut buf = Vec::new();
        for (id, name, payload) in fields {
            buf.push(*id);
            buf.extend_from_slice(&(name.len() as u16).to_be_bytes());
            buf.extend_from_slice(name.as_bytes());
            buf.extend_from_slice(payload);
        }
        buf.push(0);
        buf
    }

    /// The payload of a string tag.
    #[cfg(all(feature = "azalea-buf", feature = "simdnbt"))]
    fn string_payload(s: &str) -> Vec<u8> {
        let mut buf = (s.len() as u16).to_be_bytes().to_vec();
        buf.extend_from_slice(s.as_bytes());
        buf
    }

    /// An empty list, as a component or as the `extra` or `with` of one, used
    /// to fail the read of the whole packet.
    #[cfg(all(feature = "azalea-buf", feature = "simdnbt"))]
    #[test]
    fn nbt_empty_lists_are_read() {
        // the payload of a list is its element type and its length
        const EMPTY: [u8; 5] = [0, 0, 0, 0, 0];
        const NO_COMPOUNDS: [u8; 5] = [10, 0, 0, 0, 0];
        const NO_STRINGS: [u8; 5] = [8, 0, 0, 0, 0];
        const NO_LISTS: [u8; 5] = [9, 0, 0, 0, 0];

        for list in [EMPTY, NO_COMPOUNDS, NO_STRINGS, NO_LISTS] {
            assert_eq!(
                read_tag(9, &list).unwrap(),
                FormattedText::default(),
                "{list:?}"
            );

            let text = string_payload("hi");
            let c = compound_payload(&[(8, "text", &text), (9, "extra", &list)]);
            assert_eq!(
                read_tag(10, &c).unwrap(),
                FormattedText::from("hi"),
                "{list:?}"
            );

            let key = string_payload("a.key");
            let c = compound_payload(&[(8, "translate", &key), (9, "with", &list)]);
            assert_eq!(
                read_tag(10, &c).unwrap(),
                FormattedText::Translatable(TranslatableComponent::new("a.key".to_owned(), vec![])),
                "{list:?}"
            );
        }

        // a list of lists is a list of components in their list form
        let mut lists = vec![9, 0, 0, 0, 2];
        // ["a", "b"]
        lists.extend_from_slice(&[8, 0, 0, 0, 2]);
        lists.extend_from_slice(&string_payload("a"));
        lists.extend_from_slice(&string_payload("b"));
        // []
        lists.extend_from_slice(&EMPTY);
        assert_eq!(read_tag(9, &lists).unwrap().to_string(), "ab");
        let key = string_payload("%s|%s");
        let c = compound_payload(&[(8, "translate", &key), (9, "with", &lists)]);
        assert_eq!(read_tag(10, &c).unwrap().to_string(), "ab|");

        // a list of something that is not a component is still an error
        assert!(read_tag(9, &[5, 0, 0, 0, 1, 0, 0, 0, 0]).is_err());
    }

    /// Fields of the wrong type, and a missing or malformed separator.
    #[cfg(all(feature = "azalea-buf", feature = "simdnbt"))]
    #[test]
    fn nbt_malformed_keybind_score_selector_and_nbt_components() {
        let s = string_payload("x");
        let int = [0, 0, 0, 1];
        let empty_compound = [0];

        // a selector with no separator used to be the only one checked, and
        // an nbt component with no separator used to fail
        let c = compound_payload(&[(8, "nbt", &s), (8, "storage", &s)]);
        assert_eq!(
            read_tag(10, &c).unwrap(),
            NbtComponent::new("x", NbtSource::Storage("x".to_owned())).into()
        );
        // its separator is lenient, and the one of a selector is not
        let c = compound_payload(&[
            (8, "nbt", &s),
            (8, "block", &s),
            (10, "separator", &empty_compound),
            (1, "interpret", &[1]),
        ]);
        let mut expected = NbtComponent::new("x", NbtSource::Block("x".to_owned()));
        expected.interpret = true;
        assert_eq!(read_tag(10, &c).unwrap(), expected.into());
        let c = compound_payload(&[(8, "selector", &s), (10, "separator", &empty_compound)]);
        assert!(read_tag(10, &c).is_err());

        for fields in [
            // not strings
            &[(3u8, "keybind", &int[..])][..],
            &[(3, "selector", &int)],
            &[(3, "nbt", &int), (8, "entity", &s)],
            // a score needs a name and an objective, and nbt needs a source
            &[(10, "score", &empty_compound)],
            &[(8, "nbt", &s)],
            &[(8, "nbt", &s), (3, "entity", &int)],
            // not a component at all
            &[(3, "object", &int)],
        ] {
            assert!(
                read_tag(10, &compound_payload(fields)).is_err(),
                "{fields:?}"
            );
        }
    }

    #[cfg(all(feature = "azalea-buf", feature = "simdnbt"))]
    #[test]
    fn nbt_plain_text_is_a_string_tag() {
        // Like Component.tryCollapseToString, literal text with no style and
        // no siblings is written as a string.
        let (buf, back) = round_trip(&FormattedText::from("plain text"));
        assert_eq!(buf[0], 8, "string tag");
        assert_eq!(back, FormattedText::from("plain text"));
    }

    #[cfg(all(feature = "azalea-buf", feature = "simdnbt"))]
    #[test]
    fn nbt_translate_arg_keeps_insertion_click_and_hover() {
        use crate::{click_event::ClickEvent, hover_event::HoverEvent};

        // what Paper 1.21.4 sends for "CorpusBot1 joined the game"
        let mut name = TextComponent::new("CorpusBot1".to_owned());
        name.base.set_style(Style {
            insertion: Some("CorpusBot1".to_owned()),
            click_event: Some(ClickEvent::SuggestCommand {
                command: "/tell CorpusBot1 ".to_owned(),
            }),
            hover_event: Some(HoverEvent::ShowEntity {
                kind: "minecraft:player".to_owned(),
                id: "76c4497e-481e-3492-89da-2c512999bba5".to_owned(),
                name: Some(Box::new(FormattedText::from("CorpusBot1"))),
            }),
            ..Style::default()
        });
        let mut joined = TranslatableComponent::new(
            "multiplayer.player.joined".to_owned(),
            vec![PrimitiveOrComponent::FormattedText(FormattedText::Text(
                name,
            ))],
        );
        joined.base.set_style(Style {
            color: TextColor::parse("yellow"),
            ..Style::default()
        });
        let joined = FormattedText::Translatable(joined);
        let (buf, back) = round_trip(&joined);
        assert_eq!(back, joined);
        // the uuid is written as vanilla's int array
        let ints: [u8; 4] = 0x76c4497e_u32.to_be_bytes();
        assert!(buf.windows(4).any(|w| w == ints));
    }

    /// A `translate`/`with` chain as deep as network NBT allows. Each level is
    /// a compound holding a `with` list, so 255 levels plus the leaf use 511
    /// of the 512 levels.
    #[cfg(all(feature = "azalea-buf", feature = "simdnbt"))]
    pub(crate) fn deep_translate_chain(levels: usize) -> Vec<u8> {
        // Network NBT is the compound tag id, then the unnamed payload.
        let mut buf = vec![10u8];
        let key = |buf: &mut Vec<u8>, ty: u8, name: &str| {
            buf.push(ty);
            buf.extend_from_slice(&(name.len() as u16).to_be_bytes());
            buf.extend_from_slice(name.as_bytes());
        };
        let string = |buf: &mut Vec<u8>, s: &str| {
            buf.extend_from_slice(&(s.len() as u16).to_be_bytes());
            buf.extend_from_slice(s.as_bytes());
        };
        for _ in 0..levels {
            key(&mut buf, 8, "translate");
            string(&mut buf, "chat.type.text");
            // styled, so the item isn't collapsed to a plain string
            key(&mut buf, 1, "bold");
            buf.push(1);
            key(&mut buf, 9, "with");
            buf.push(10);
            buf.extend_from_slice(&1i32.to_be_bytes());
        }
        key(&mut buf, 8, "text");
        string(&mut buf, "leaf");
        // Close the leaf compound, then the compound of each level. Each list
        // has exactly one element, so it closes by count.
        buf.extend(std::iter::repeat_n(0u8, levels + 1));
        buf
    }

    #[cfg(all(feature = "azalea-buf", feature = "simdnbt"))]
    #[test]
    fn deep_translate_with_chain_is_linear() {
        // bot threads have a 16 MB stack
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(deep_translate_with_chain_is_linear_inner)
            .unwrap()
            .join()
            .unwrap();
    }
    #[cfg(all(feature = "azalea-buf", feature = "simdnbt"))]
    fn deep_translate_with_chain_is_linear_inner() {
        let levels = 255;
        let buf = deep_translate_chain(levels);
        // The fastest of a few reads: one read takes about 2 ms, and on a busy
        // host the thread can lose more than the limit to the scheduler. A read
        // that isn't linear is over the limit every time.
        let (elapsed, c) = (0..5)
            .map(|_| {
                let start = std::time::Instant::now();
                let c = FormattedText::azalea_read(&mut Cursor::new(&buf[..])).unwrap();
                (start.elapsed(), c)
            })
            .min_by_key(|(elapsed, _)| *elapsed)
            .unwrap();
        assert!(
            elapsed < std::time::Duration::from_millis(10),
            "took {elapsed:?}"
        );

        let mut depth = 0;
        let mut cur = &c;
        while let FormattedText::Translatable(t) = cur {
            depth += 1;
            match &t.args[..] {
                [PrimitiveOrComponent::FormattedText(next)] => cur = next,
                [PrimitiveOrComponent::String(s)] => {
                    assert_eq!(s, "leaf");
                    break;
                }
                other => panic!("unexpected args {other:?}"),
            }
        }
        assert_eq!(depth, levels);
    }

    /// `levels` components, each with a show_text hover event holding the
    /// next. The innermost has `width` text siblings. Every level holds the
    /// whole rest of the tree in its hover event.
    #[cfg(all(feature = "azalea-buf", feature = "simdnbt"))]
    fn deep_hover_chain(levels: usize, width: usize) -> Vec<u8> {
        let mut buf = vec![10u8];
        let key = |buf: &mut Vec<u8>, ty: u8, name: &str| {
            buf.push(ty);
            buf.extend_from_slice(&(name.len() as u16).to_be_bytes());
            buf.extend_from_slice(name.as_bytes());
        };
        let string = |buf: &mut Vec<u8>, s: &str| {
            buf.extend_from_slice(&(s.len() as u16).to_be_bytes());
            buf.extend_from_slice(s.as_bytes());
        };
        for _ in 0..levels {
            key(&mut buf, 8, "text");
            string(&mut buf, "x");
            key(&mut buf, 10, "hoverEvent");
            key(&mut buf, 8, "action");
            string(&mut buf, "show_text");
            key(&mut buf, 10, "contents");
        }
        key(&mut buf, 8, "text");
        string(&mut buf, "leaf");
        key(&mut buf, 9, "extra");
        buf.push(10);
        buf.extend_from_slice(&(width as i32).to_be_bytes());
        for _ in 0..width {
            key(&mut buf, 8, "text");
            string(&mut buf, "a");
            buf.push(0);
        }
        // Close the leaf. Then, for each level, close its contents and
        // hoverEvent compounds and the level itself.
        buf.push(0);
        buf.extend(std::iter::repeat_n(0u8, levels * 2));
        buf
    }

    #[cfg(all(feature = "azalea-buf", feature = "simdnbt"))]
    fn on_bot_thread(f: impl FnOnce() + Send + 'static) {
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(f)
            .unwrap()
            .join()
            .unwrap();
    }

    #[cfg(all(feature = "azalea-buf", feature = "simdnbt"))]
    #[test]
    fn deep_hover_chain_is_linear() {
        on_bot_thread(|| {
            let parse = |levels| {
                let buf = deep_hover_chain(levels, 12_000);
                let start = std::time::Instant::now();
                FormattedText::azalea_read(&mut Cursor::new(&buf[..])).unwrap();
                start.elapsed()
            };
            // 254 hover levels over 12 000 siblings is about 2 MB of
            // accounted NBT. The leaf sits at NBT depth 509 and its siblings
            // at 511. This should cost about the same as one level over the
            // same siblings. Cloning the hover event of each level made it
            // 254 times as much.
            let shallow = parse(1);
            let deep = parse(254);
            assert!(
                deep < shallow * 5 + std::time::Duration::from_millis(50)
                    && deep < std::time::Duration::from_secs(1),
                "1 level {shallow:?}, 254 levels {deep:?}"
            );
        });
    }

    #[cfg(all(feature = "azalea-buf", feature = "simdnbt"))]
    #[test]
    fn long_text_with_legacy_codes_is_linear() {
        // the longest NBT string (65 535 bytes), with legacy formatting codes
        let text = "\u{a7}cab".repeat(65535 / 5);
        let mut buf = vec![8u8];
        buf.extend_from_slice(&(text.len() as u16).to_be_bytes());
        buf.extend_from_slice(text.as_bytes());
        let start = std::time::Instant::now();
        let c = FormattedText::azalea_read(&mut Cursor::new(&buf[..])).unwrap();
        let plain = c.to_string();
        let elapsed = start.elapsed();
        assert_eq!(plain.len(), 2 * (65535 / 5));
        assert!(elapsed < std::time::Duration::from_secs(1), "{elapsed:?}");
    }

    #[cfg(all(feature = "azalea-buf", feature = "simdnbt"))]
    #[test]
    fn display_of_deep_chains_is_linear() {
        on_bot_thread(|| {
            // 255 levels of `extra` over 40 000 siblings, about what 2 MB of
            // NBT holds. Also a 255-level translate chain over 60 000
            // characters.
            let mut c = TextComponent::new("leaf");
            for _ in 0..40_000 {
                c.base.siblings.push(FormattedText::from("a"));
            }
            let mut c = FormattedText::Text(c);
            for _ in 0..255 {
                let mut parent = TextComponent::new("x");
                parent.base.siblings.push(c);
                c = FormattedText::Text(parent);
            }
            let mut t = FormattedText::from("b".repeat(60_000));
            for _ in 0..255 {
                t = FormattedText::Translatable(TranslatableComponent::new(
                    "chat.square_brackets".to_owned(),
                    vec![PrimitiveOrComponent::FormattedText(t)],
                ));
            }
            let start = std::time::Instant::now();
            let a = c.to_string();
            let b = t.to_string();
            let elapsed = start.elapsed();
            assert_eq!(a.len(), 255 + 4 + 40_000);
            assert!(b.len() > 60_000);
            assert!(elapsed < std::time::Duration::from_secs(1), "{elapsed:?}");
        });
    }

    #[cfg(all(feature = "azalea-buf", feature = "simdnbt"))]
    #[test]
    fn rendering_under_a_big_hover_is_linear() {
        use crate::hover_event::HoverEvent;
        on_bot_thread(|| {
            // A component whose hover text has 6000 parts, with 6000
            // siblings. Inheriting the hover event would clone it for each
            // sibling.
            let mut hover = TextComponent::new("h");
            for _ in 0..6000 {
                hover.base.siblings.push(FormattedText::from("a"));
            }
            let mut c = TextComponent::new("x");
            c.base.set_style(Style {
                hover_event: Some(HoverEvent::ShowText {
                    value: Box::new(FormattedText::Text(hover)),
                }),
                ..Style::default()
            });
            for _ in 0..6000 {
                c.base.siblings.push(FormattedText::from("b"));
            }
            let c = FormattedText::Text(c);
            let start = std::time::Instant::now();
            let ansi = c.to_ansi();
            let html = c.to_html();
            let elapsed = start.elapsed();
            assert!(ansi.contains('b') && html.contains('b'));
            assert!(elapsed < std::time::Duration::from_secs(1), "{elapsed:?}");
        });
    }

    #[cfg(all(feature = "azalea-buf", feature = "simdnbt"))]
    #[test]
    fn nbt_translatable_keeps_extra_and_fallback() {
        let mut c = TranslatableComponent::with_fallback(
            "a.key".to_owned(),
            Some("fallback %s".to_owned()),
            vec![PrimitiveOrComponent::Integer(3)],
        );
        c.base.siblings.push(FormattedText::from("\n"));
        c.base
            .siblings
            .push(FormattedText::Translatable(TranslatableComponent::new(
                "b.key".to_owned(),
                vec![],
            )));
        let c = FormattedText::Translatable(c);
        let (_, back) = round_trip(&c);
        assert_eq!(back, c);
    }
}
