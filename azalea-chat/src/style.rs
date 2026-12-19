use std::{
    borrow::Cow,
    fmt::{self, Display, Write},
};

#[cfg(feature = "azalea-buf")]
use azalea_buf::AzBuf;
use serde::{Serialize, Serializer, ser::SerializeMap};
use serde_json::Value;
#[cfg(feature = "simdnbt")]
use simdnbt::owned::{NbtCompound, NbtTag};

use crate::{click_event::ClickEvent, hover_event::HoverEvent};

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct TextColor {
    pub value: u32,
    pub name: Option<String>,
}

impl Serialize for TextColor {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.serialize())
    }
}

#[cfg(feature = "simdnbt")]
impl simdnbt::ToNbtTag for TextColor {
    fn to_nbt_tag(self) -> simdnbt::owned::NbtTag {
        match self.serialize() {
            Cow::Borrowed(s) => NbtTag::String(s.into()),
            Cow::Owned(s) => NbtTag::String(s.into()),
        }
    }
}

impl TextColor {
    fn new(value: u32, name: Option<String>) -> Self {
        Self { value, name }
    }

    fn serialize(&self) -> Cow<'_, str> {
        if let Some(name) = &self.name {
            if name.bytes().all(|b| !b.is_ascii_uppercase()) {
                Cow::Borrowed(name)
            } else {
                Cow::Owned(name.to_ascii_lowercase())
            }
        } else {
            Cow::Owned(self.format_value())
        }
    }

    pub fn format_value(&self) -> String {
        HexColor(self.value).to_string()
    }

    /// Parse a text component in the same way that Minecraft does.
    ///
    /// This supports named colors and hex codes.
    pub fn parse(value: &str) -> Option<TextColor> {
        if let Some(hex) = value.strip_prefix('#') {
            let n = u32::from_str_radix(hex, 16).ok()?;
            return Some(TextColor::from_rgb(n));
        }
        for formatter in &ChatFormatting::FORMATTERS {
            if formatter.is_format() {
                continue;
            }
            if formatter.name().eq_ignore_ascii_case(value) {
                return Some(TextColor {
                    value: formatter.color()?,
                    name: Some(formatter.name().to_owned()),
                });
            }
        }
        None
    }

    pub(crate) fn from_rgb(value: u32) -> TextColor {
        TextColor { value, name: None }
    }
}

impl Display for TextColor {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}", self.serialize())
    }
}

/// Displays the RGB value of a color as `#RRGGBB`.
struct HexColor(u32);

impl Display for HexColor {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "#{:06X}", self.0)
    }
}

pub struct Ansi;
impl Ansi {
    pub const BOLD: &'static str = "\u{1b}[1m";
    pub const ITALIC: &'static str = "\u{1b}[3m";
    pub const UNDERLINED: &'static str = "\u{1b}[4m";
    pub const STRIKETHROUGH: &'static str = "\u{1b}[9m";
    // "Conceal or hide"
    pub const OBFUSCATED: &'static str = "\u{1b}[8m";
    pub const RESET: &'static str = "\u{1b}[m";

    pub fn rgb(value: u32) -> String {
        let mut code = String::new();
        // writing to a `String` does not fail
        let _ = Self::write_rgb(&mut code, value);
        code
    }

    /// Writes the code that [`Self::rgb`] returns to `out`.
    pub fn write_rgb(out: &mut impl Write, value: u32) -> fmt::Result {
        write!(
            out,
            "\u{1b}[38;2;{};{};{}m",
            (value >> 16) & 0xFF,
            (value >> 8) & 0xFF,
            value & 0xFF
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[cfg_attr(feature = "azalea-buf", derive(AzBuf))]
pub enum ChatFormatting {
    Black,
    DarkBlue,
    DarkGreen,
    DarkAqua,
    DarkRed,
    DarkPurple,
    Gold,
    Gray,
    DarkGray,
    Blue,
    Green,
    Aqua,
    Red,
    LightPurple,
    Yellow,
    White,
    Obfuscated,
    Strikethrough,
    Bold,
    Underline,
    Italic,
    Reset,
}

impl ChatFormatting {
    pub const FORMATTERS: [Self; 22] = [
        Self::Black,
        Self::DarkBlue,
        Self::DarkGreen,
        Self::DarkAqua,
        Self::DarkRed,
        Self::DarkPurple,
        Self::Gold,
        Self::Gray,
        Self::DarkGray,
        Self::Blue,
        Self::Green,
        Self::Aqua,
        Self::Red,
        Self::LightPurple,
        Self::Yellow,
        Self::White,
        Self::Obfuscated,
        Self::Strikethrough,
        Self::Bold,
        Self::Underline,
        Self::Italic,
        Self::Reset,
    ];

    pub fn name(&self) -> &'static str {
        match self {
            Self::Black => "black",
            Self::DarkBlue => "dark_blue",
            Self::DarkGreen => "dark_green",
            Self::DarkAqua => "dark_aqua",
            Self::DarkRed => "dark_red",
            Self::DarkPurple => "dark_purple",
            Self::Gold => "gold",
            Self::Gray => "gray",
            Self::DarkGray => "dark_gray",
            Self::Blue => "blue",
            Self::Green => "green",
            Self::Aqua => "aqua",
            Self::Red => "red",
            Self::LightPurple => "light_purple",
            Self::Yellow => "yellow",
            Self::White => "white",
            Self::Obfuscated => "obfuscated",
            Self::Strikethrough => "strikethrough",
            Self::Bold => "bold",
            Self::Underline => "underline",
            Self::Italic => "italic",
            Self::Reset => "reset",
        }
    }

    pub fn from_name(name: &str) -> Option<&'static Self> {
        Self::FORMATTERS
            .iter()
            .find(|&formatter| formatter.name() == name)
    }

    pub fn code(&self) -> char {
        match self {
            Self::Black => '0',
            Self::DarkBlue => '1',
            Self::DarkGreen => '2',
            Self::DarkAqua => '3',
            Self::DarkRed => '4',
            Self::DarkPurple => '5',
            Self::Gold => '6',
            Self::Gray => '7',
            Self::DarkGray => '8',
            Self::Blue => '9',
            Self::Green => 'a',
            Self::Aqua => 'b',
            Self::Red => 'c',
            Self::LightPurple => 'd',
            Self::Yellow => 'e',
            Self::White => 'f',
            Self::Obfuscated => 'k',
            Self::Strikethrough => 'm',
            Self::Bold => 'l',
            Self::Underline => 'n',
            Self::Italic => 'o',
            Self::Reset => 'r',
        }
    }

    /// The formatting a legacy formatting code (the character after a `§`)
    /// stands for.
    ///
    /// Like vanilla `ChatFormatting.getByCode`, this lowercases the code
    /// first, so `§C` is red like `§c`.
    pub fn from_code(code: char) -> Option<Self> {
        // Java's `Character.toLowerCase` also maps `K` (the Kelvin sign) to
        // `k`. A code whose lowercase is more than one character is none of
        // the codes.
        let mut lowercase = code.to_lowercase();
        let (Some(code), None) = (lowercase.next(), lowercase.next()) else {
            return None;
        };
        Some(match code {
            '0' => Self::Black,
            '1' => Self::DarkBlue,
            '2' => Self::DarkGreen,
            '3' => Self::DarkAqua,
            '4' => Self::DarkRed,
            '5' => Self::DarkPurple,
            '6' => Self::Gold,
            '7' => Self::Gray,
            '8' => Self::DarkGray,
            '9' => Self::Blue,
            'a' => Self::Green,
            'b' => Self::Aqua,
            'c' => Self::Red,
            'd' => Self::LightPurple,
            'e' => Self::Yellow,
            'f' => Self::White,
            'k' => Self::Obfuscated,
            'm' => Self::Strikethrough,
            'l' => Self::Bold,
            'n' => Self::Underline,
            'o' => Self::Italic,
            'r' => Self::Reset,
            _ => return None,
        })
    }

    pub fn is_format(&self) -> bool {
        matches!(
            self,
            Self::Obfuscated
                | Self::Strikethrough
                | Self::Bold
                | Self::Underline
                | Self::Italic
                | Self::Reset
        )
    }

    pub fn color(&self) -> Option<u32> {
        Some(match self {
            Self::Black => 0,
            Self::DarkBlue => 170,
            Self::DarkGreen => 43520,
            Self::DarkAqua => 43690,
            Self::DarkRed => 11141120,
            Self::DarkPurple => 11141290,
            Self::Gold => 16755200,
            Self::Gray => 11184810,
            Self::DarkGray => 5592405,
            Self::Blue => 5592575,
            Self::Green => 5635925,
            Self::Aqua => 5636095,
            Self::Red => 16733525,
            Self::LightPurple => 16733695,
            Self::Yellow => 16777045,
            Self::White => 16777215,
            _ => return None,
        })
    }
}

// from ChatFormatting to TextColor
impl TryFrom<ChatFormatting> for TextColor {
    type Error = String;

    fn try_from(formatter: ChatFormatting) -> Result<Self, Self::Error> {
        if formatter.is_format() {
            return Err(format!("{} is not a color", formatter.name()));
        }
        let color = formatter.color().unwrap_or(0);
        Ok(Self::new(color, Some(formatter.name().to_owned())))
    }
}

/// The key that a style field is serialized as, which is the field name unless
/// it was given with `as "key"`.
macro_rules! style_key {
    ($field:ident) => {
        stringify!($field)
    };
    ($field:ident, $key:literal) => {
        $key
    };
}

macro_rules! define_style_struct {
    ($($(#[$doc:meta])* $field:ident $(as $key:literal)? : $type:ty),* $(,)?) => {
        #[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
        #[non_exhaustive]
        pub struct Style {
            $(
                #[serde(skip_serializing_if = "Option::is_none")]
                $(#[serde(rename = $key)])?
                $(#[$doc])*
                pub $field: Option<$type>,
            )*
        }

        impl Style {
            /// A style that sets nothing, like [`Style::default`]. This one is
            /// a `const fn`, so it can be the value of a `static`.
            pub const fn empty() -> Self {
                Self {
                    $($field: None,)*
                }
            }

            $(
                pub fn $field(mut self, value: impl Into<Option<$type>>) -> Self {
                    self.$field = value.into();
                    self
                }
            )*

            pub fn serialize_map<S>(&self, state: &mut S::SerializeMap) -> Result<(), S::Error>
            where
                S: serde::Serializer,
            {
                $(
                    if let Some(value) = &self.$field {
                        state.serialize_entry(style_key!($field $(, $key)?), value)?;
                    }
                )*
                Ok(())
            }
        }

        #[cfg(feature = "simdnbt")]
        impl simdnbt::Serialize for Style {
            fn to_compound(self) -> NbtCompound {
                let mut compound = NbtCompound::new();

                $(
                    if let Some(value) = self.$field {
                        compound.insert(style_key!($field $(, $key)?), value);
                    }
                )*

                compound
            }
        }
    };
}

define_style_struct! {
    color: TextColor,
    shadow_color: u32,
    bold: bool,
    italic: bool,
    underlined: bool,
    strikethrough: bool,
    obfuscated: bool,
    click_event as "clickEvent": ClickEvent,
    hover_event as "hoverEvent": HoverEvent,
    insertion: String,
    /// Represented as an `Identifier`.
    font: String,
}

impl Style {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn deserialize(json: &Value) -> Style {
        let Some(j) = json.as_object() else {
            return Style::default();
        };

        Style {
            color: j
                .get("color")
                .and_then(|v| v.as_str())
                .and_then(TextColor::parse),
            shadow_color: j
                .get("shadow_color")
                .and_then(|v| v.as_u64())
                .map(|v| v as u32),
            bold: j.get("bold").and_then(|v| v.as_bool()),
            italic: j.get("italic").and_then(|v| v.as_bool()),
            underlined: j.get("underlined").and_then(|v| v.as_bool()),
            strikethrough: j.get("strikethrough").and_then(|v| v.as_bool()),
            obfuscated: j.get("obfuscated").and_then(|v| v.as_bool()),
            click_event: j.get("clickEvent").and_then(ClickEvent::deserialize),
            hover_event: j.get("hoverEvent").and_then(HoverEvent::deserialize),
            insertion: j
                .get("insertion")
                .and_then(|v| v.as_str())
                .map(|s| s.to_owned()),
            font: j.get("font").and_then(|v| v.as_str()).map(|s| s.to_owned()),
        }
    }

    /// Whether every field is unset, like vanilla `Style.isEmpty`. Unlike
    /// [`Style::is_empty`], this also checks events, insertion, font and
    /// shadow color.
    pub fn is_unstyled(&self) -> bool {
        *self == Style::default()
    }

    /// Check if a style has no attributes set
    pub fn is_empty(&self) -> bool {
        RenderStyle::from(self).is_empty()
    }

    /// find the necessary ansi code to get from this style to another
    pub fn compare_ansi(&self, after: &Style) -> String {
        RenderStyle::from(self).compare_ansi(&after.into())
    }

    /// Returns a new style that is a merge of self and other.
    /// For any field that `other` does not specify (is None), self's value is
    /// used.
    pub fn merged_with(&self, other: &Style) -> Style {
        Style {
            color: other.color.clone().or(self.color.clone()),
            shadow_color: other.shadow_color.or(self.shadow_color),
            bold: other.bold.or(self.bold),
            italic: other.italic.or(self.italic),
            underlined: other.underlined.or(self.underlined),
            strikethrough: other.strikethrough.or(self.strikethrough),
            obfuscated: other.obfuscated.or(self.obfuscated),
            click_event: other.click_event.clone().or(self.click_event.clone()),
            hover_event: other.hover_event.clone().or(self.hover_event.clone()),
            insertion: other.insertion.clone().or(self.insertion.clone()),
            font: other.font.clone().or(self.font.clone()),
        }
    }

    /// Like [`Self::merged_with`], but takes both styles by value so nothing
    /// is cloned. A hover event can hold a whole component tree.
    pub fn merged_with_owned(self, other: Style) -> Style {
        Style {
            color: other.color.or(self.color),
            shadow_color: other.shadow_color.or(self.shadow_color),
            bold: other.bold.or(self.bold),
            italic: other.italic.or(self.italic),
            underlined: other.underlined.or(self.underlined),
            strikethrough: other.strikethrough.or(self.strikethrough),
            obfuscated: other.obfuscated.or(self.obfuscated),
            click_event: other.click_event.or(self.click_event),
            hover_event: other.hover_event.or(self.hover_event),
            insertion: other.insertion.or(self.insertion),
            font: other.font.or(self.font),
        }
    }

    /// Apply a ChatFormatting to this style
    pub fn apply_formatting(&mut self, formatting: &ChatFormatting) {
        match *formatting {
            ChatFormatting::Bold => self.bold = Some(true),
            ChatFormatting::Italic => self.italic = Some(true),
            ChatFormatting::Underline => self.underlined = Some(true),
            ChatFormatting::Strikethrough => self.strikethrough = Some(true),
            ChatFormatting::Obfuscated => self.obfuscated = Some(true),
            ChatFormatting::Reset => {
                self.color = None;
                self.bold = None;
                self.italic = None;
                self.underlined = None;
                self.strikethrough = None;
                self.obfuscated = None;
            }
            formatter => {
                // if it's a color, set it
                if let Some(color) = formatter.color() {
                    self.color = Some(TextColor::from_rgb(color));
                }
            }
        }
    }

    /// Apply the formatting of a legacy formatting code (`§c`) to this style,
    /// like vanilla `Style.applyLegacyFormat`.
    ///
    /// Unlike [`Self::apply_formatting`], a color also turns off bold, italic,
    /// underline, strikethrough and obfuscation. `§l§cx` is a red `x` that is
    /// not bold.
    pub fn apply_legacy_formatting(&mut self, formatting: &ChatFormatting) {
        if formatting.color().is_some() {
            self.reset_legacy_decorations();
        }
        self.apply_formatting(formatting);
    }

    /// Turn off every decoration, like a legacy color code does. They are set
    /// to `false` instead of unset so that they are also off under a parent
    /// that has them on.
    pub(crate) fn reset_legacy_decorations(&mut self) {
        self.bold = Some(false);
        self.italic = Some(false);
        self.underlined = Some(false);
        self.strikethrough = Some(false);
        self.obfuscated = Some(false);
    }

    pub fn get_html_style(&self) -> String {
        RenderStyle::from(self).get_html_style()
    }
}

/// The part of a [`Style`] that changes how text looks in a terminal or in
/// HTML: the color and the five decorations.
///
/// Rendering walks a component tree with this and not with the [`Style`]s
/// themselves. A `Style` can own a hover event (a whole component tree), a
/// click event and an insertion string, and merging and keeping styles during
/// the walk would clone those for every component. This is `Copy`.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct RenderStyle {
    /// The RGB value of the color, like [`TextColor::value`].
    pub color: Option<u32>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub underlined: Option<bool>,
    pub strikethrough: Option<bool>,
    pub obfuscated: Option<bool>,
}

impl From<&Style> for RenderStyle {
    fn from(style: &Style) -> Self {
        Self {
            color: style.color.as_ref().map(|color| color.value),
            bold: style.bold,
            italic: style.italic,
            underlined: style.underlined,
            strikethrough: style.strikethrough,
            obfuscated: style.obfuscated,
        }
    }
}

impl RenderStyle {
    /// Check if a style has no attributes set
    pub fn is_empty(&self) -> bool {
        self.color.is_none()
            && self.bold.is_none()
            && self.italic.is_none()
            && self.underlined.is_none()
            && self.strikethrough.is_none()
            && self.obfuscated.is_none()
    }

    /// Returns a new style that is a merge of self and other.
    /// For any field that `other` does not specify (is None), self's value is
    /// used.
    pub fn merged_with(self, other: RenderStyle) -> RenderStyle {
        RenderStyle {
            color: other.color.or(self.color),
            bold: other.bold.or(self.bold),
            italic: other.italic.or(self.italic),
            underlined: other.underlined.or(self.underlined),
            strikethrough: other.strikethrough.or(self.strikethrough),
            obfuscated: other.obfuscated.or(self.obfuscated),
        }
    }

    /// find the necessary ansi code to get from this style to another
    pub fn compare_ansi(&self, after: &RenderStyle) -> String {
        let mut ansi_codes = String::new();
        // writing to a `String` does not fail
        let _ = self.write_ansi_diff(after, &mut ansi_codes);
        ansi_codes
    }

    /// Writes what [`Self::compare_ansi`] returns to `out`.
    pub fn write_ansi_diff(&self, after: &RenderStyle, out: &mut impl Write) -> fmt::Result {
        let should_reset =
            // if any property used to be true and now it's not, reset
            (self.bold.unwrap_or_default() && !after.bold.unwrap_or_default()) ||
            (self.italic.unwrap_or_default() && !after.italic.unwrap_or_default()) ||
            (self.underlined.unwrap_or_default() && !after.underlined.unwrap_or_default()) ||
            (self.strikethrough.unwrap_or_default() && !after.strikethrough.unwrap_or_default()) ||
            (self.obfuscated.unwrap_or_default() && !after.obfuscated.unwrap_or_default());

        let before = if should_reset {
            out.write_str(Ansi::RESET)?;
            RenderStyle::default()
        } else {
            *self
        };

        // if any property was false/default and now it's true, add the right
        // ansi codes
        if !before.bold.unwrap_or_default() && after.bold.unwrap_or_default() {
            out.write_str(Ansi::BOLD)?;
        }
        if !before.italic.unwrap_or_default() && after.italic.unwrap_or_default() {
            out.write_str(Ansi::ITALIC)?;
        }
        if !before.underlined.unwrap_or_default() && after.underlined.unwrap_or_default() {
            out.write_str(Ansi::UNDERLINED)?;
        }
        if !before.strikethrough.unwrap_or_default() && after.strikethrough.unwrap_or_default() {
            out.write_str(Ansi::STRIKETHROUGH)?;
        }
        if !before.obfuscated.unwrap_or_default() && after.obfuscated.unwrap_or_default() {
            out.write_str(Ansi::OBFUSCATED)?;
        }

        // if the new color is different and not none, set color
        if let Some(after_color) = after.color
            && before.color != Some(after_color)
        {
            Ansi::write_rgb(out, after_color)?;
        }

        Ok(())
    }

    /// The CSS declarations for this style, for the `style` attribute of an
    /// HTML element.
    pub fn get_html_style(&self) -> String {
        let mut style = String::new();
        // writing to a `String` does not fail
        let _ = self.write_html_style(&mut style);
        style
    }

    /// Writes what [`Self::get_html_style`] returns to `out`.
    pub fn write_html_style(&self, out: &mut impl Write) -> fmt::Result {
        if let Some(color) = self.color {
            write!(out, "color:{};", HexColor(color))?;
        }
        if let Some(bold) = self.bold {
            write!(out, "font-weight:{};", if bold { "bold" } else { "normal" })?;
        }
        if let Some(italic) = self.italic {
            write!(
                out,
                "font-style:{};",
                if italic { "italic" } else { "normal" }
            )?;
        }
        // Underline and strikethrough are both `text-decoration`. As two
        // declarations, the second would replace the first.
        if self.underlined.is_some() || self.strikethrough.is_some() {
            let lines = match (
                self.underlined.unwrap_or_default(),
                self.strikethrough.unwrap_or_default(),
            ) {
                (true, true) => "underline line-through",
                (true, false) => "underline",
                (false, true) => "line-through",
                (false, false) => "none",
            };
            write!(out, "text-decoration:{lines};")?;
        }
        if let Some(obfuscated) = self.obfuscated
            && obfuscated
        {
            out.write_str("filter:blur(2px);")?;
        }

        Ok(())
    }
}

#[cfg(feature = "simdnbt")]
impl simdnbt::Deserialize for Style {
    fn from_compound(
        compound: simdnbt::borrow::NbtCompound,
    ) -> Result<Self, simdnbt::DeserializeError> {
        use crate::get_in_compound;

        let color: Option<TextColor> = compound
            .string("color")
            .and_then(|v| TextColor::parse(&v.to_str()));
        let shadow_color = get_in_compound(&compound, "shadow_color").ok();
        let bold = get_in_compound(&compound, "bold").ok();
        let italic = get_in_compound(&compound, "italic").ok();
        let underlined = get_in_compound(&compound, "underlined").ok();
        let strikethrough = get_in_compound(&compound, "strikethrough").ok();
        let obfuscated = get_in_compound(&compound, "obfuscated").ok();
        let click_event = get_in_compound(&compound, "clickEvent").ok();
        let hover_event = get_in_compound(&compound, "hoverEvent").ok();
        let insertion = get_in_compound(&compound, "insertion").ok();
        let font = get_in_compound(&compound, "font").ok();
        Ok(Style {
            color,
            shadow_color,
            bold,
            italic,
            underlined,
            strikethrough,
            obfuscated,
            click_event,
            hover_event,
            insertion,
            font,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_color_named_colors() {
        assert_eq!(TextColor::parse("red").unwrap().value, 16733525);
    }
    #[test]
    fn text_color_hex_colors() {
        assert_eq!(TextColor::parse("#a1b2c3").unwrap().value, 10597059);
    }

    #[test]
    fn ansi_difference_should_reset() {
        let style_a = Style {
            bold: Some(true),
            italic: Some(true),
            ..Style::default()
        };
        let style_b = Style {
            bold: Some(false),
            italic: Some(true),
            ..Style::default()
        };
        let ansi_difference = style_a.compare_ansi(&style_b);
        assert_eq!(
            ansi_difference,
            format!(
                "{reset}{italic}",
                reset = Ansi::RESET,
                italic = Ansi::ITALIC
            )
        )
    }
    #[test]
    fn ansi_difference_shouldnt_reset() {
        let style_a = Style {
            bold: Some(true),
            ..Style::default()
        };
        let style_b = Style {
            bold: Some(true),
            italic: Some(true),
            ..Style::default()
        };
        let ansi_difference = style_a.compare_ansi(&style_b);
        assert_eq!(ansi_difference, Ansi::ITALIC)
    }

    #[test]
    fn test_from_code() {
        assert_eq!(
            ChatFormatting::from_code('a').unwrap(),
            ChatFormatting::Green
        );
    }

    #[test]
    fn test_apply_formatting() {
        let mut style = Style::default();
        style.apply_formatting(&ChatFormatting::Bold);
        style.apply_formatting(&ChatFormatting::Red);
        assert_eq!(style.color, Some(TextColor::from_rgb(16733525)));
    }

    /// Vanilla `ChatFormatting.getByCode` lowercases the code first.
    #[test]
    fn from_code_is_case_insensitive() {
        for formatter in ChatFormatting::FORMATTERS {
            let code = formatter.code();
            assert_eq!(ChatFormatting::from_code(code), Some(formatter));
            assert_eq!(
                ChatFormatting::from_code(code.to_ascii_uppercase()),
                Some(formatter)
            );
        }
        // Java lowercases the Kelvin sign to `k`
        assert_eq!(
            ChatFormatting::from_code('\u{212a}'),
            Some(ChatFormatting::Obfuscated)
        );
        assert_eq!(ChatFormatting::from_code('g'), None);
        assert_eq!(ChatFormatting::from_code('G'), None);
        assert_eq!(ChatFormatting::from_code('#'), None);
        // lowercases to two characters
        assert_eq!(ChatFormatting::from_code('\u{130}'), None);
    }

    #[test]
    fn legacy_color_turns_decorations_off() {
        let mut style = Style::default();
        style.apply_legacy_formatting(&ChatFormatting::Bold);
        style.apply_legacy_formatting(&ChatFormatting::Italic);
        assert_eq!(style.bold, Some(true));
        assert_eq!(style.italic, Some(true));

        style.apply_legacy_formatting(&ChatFormatting::Red);
        assert_eq!(style.color, Some(TextColor::from_rgb(16733525)));
        for decoration in [
            style.bold,
            style.italic,
            style.underlined,
            style.strikethrough,
            style.obfuscated,
        ] {
            assert_eq!(decoration, Some(false));
        }

        // a decoration, and `apply_formatting` with a color, leave them
        style.apply_legacy_formatting(&ChatFormatting::Underline);
        style.apply_formatting(&ChatFormatting::Blue);
        assert_eq!(style.underlined, Some(true));

        style.apply_legacy_formatting(&ChatFormatting::Reset);
        assert_eq!(style, Style::default());
    }

    /// `RenderStyle` is what rendering keeps for every component in place of
    /// a `Style`: only the color and the decorations, and `Copy`.
    #[test]
    fn render_style_is_the_color_and_decorations_of_a_style() {
        fn assert_copy<T: Copy>() {}
        assert_copy::<RenderStyle>();
        assert_eq!(size_of::<RenderStyle>(), 16);
        assert!(size_of::<RenderStyle>() < size_of::<Style>());

        let style = Style {
            color: TextColor::parse("red"),
            shadow_color: Some(1),
            bold: Some(true),
            italic: Some(false),
            obfuscated: Some(true),
            click_event: Some(ClickEvent::RunCommand {
                command: "/a".to_owned(),
            }),
            insertion: Some("b".to_owned()),
            font: Some("minecraft:uniform".to_owned()),
            ..Style::default()
        };
        let render = RenderStyle::from(&style);
        assert_eq!(
            render,
            RenderStyle {
                color: Some(0xFF5555),
                bold: Some(true),
                italic: Some(false),
                underlined: None,
                strikethrough: None,
                obfuscated: Some(true),
            }
        );
        assert!(!render.is_empty());
        assert!(RenderStyle::from(&Style::default()).is_empty());
        // events, insertion, font and shadow color are not looks
        assert!(!Style::default().insertion("b".to_owned()).is_unstyled());
        assert!(Style::default().insertion("b".to_owned()).is_empty());

        // a `Style` renders as its `RenderStyle` does
        let plain = RenderStyle::default();
        assert_eq!(
            Style::default().compare_ansi(&style),
            plain.compare_ansi(&render)
        );
        assert_eq!(
            plain.compare_ansi(&render),
            format!("{}{}{}", Ansi::BOLD, Ansi::OBFUSCATED, Ansi::rgb(0xFF5555))
        );
        assert_eq!(style.get_html_style(), render.get_html_style());
    }

    #[test]
    fn render_style_merge_prefers_the_child() {
        let parent = RenderStyle {
            color: Some(1),
            bold: Some(true),
            italic: Some(true),
            ..RenderStyle::default()
        };
        let child = RenderStyle {
            color: Some(2),
            bold: Some(false),
            underlined: Some(true),
            ..RenderStyle::default()
        };
        assert_eq!(
            parent.merged_with(child),
            RenderStyle {
                color: Some(2),
                bold: Some(false),
                italic: Some(true),
                underlined: Some(true),
                strikethrough: None,
                obfuscated: None,
            }
        );
        assert_eq!(parent.merged_with(RenderStyle::default()), parent);
        assert_eq!(RenderStyle::default().merged_with(child), child);
    }

    /// The writers give what the `String` functions return, appended to what
    /// is already there.
    #[test]
    fn ansi_and_html_are_written_in_place() {
        let before = RenderStyle {
            color: Some(0xFF5555),
            bold: Some(true),
            underlined: Some(true),
            ..RenderStyle::default()
        };
        let after = RenderStyle {
            color: Some(0xA),
            italic: Some(true),
            underlined: Some(true),
            obfuscated: Some(false),
            ..RenderStyle::default()
        };

        let mut out = "x".to_owned();
        before.write_ansi_diff(&after, &mut out).unwrap();
        assert_eq!(
            out,
            format!(
                "x{}{}{}{}",
                Ansi::RESET,
                Ansi::ITALIC,
                Ansi::UNDERLINED,
                Ansi::rgb(0xA)
            )
        );
        assert_eq!(out[1..], before.compare_ansi(&after));
        // the same color again is not written
        assert_eq!(after.compare_ansi(&after), "");
        // no color is not a change of color
        assert_eq!(before.compare_ansi(&RenderStyle::default()), Ansi::RESET);

        let mut out = "x".to_owned();
        after.write_html_style(&mut out).unwrap();
        assert_eq!(
            out,
            "xcolor:#00000A;font-style:italic;text-decoration:underline;"
        );
        assert_eq!(out[1..], after.get_html_style());
        assert_eq!(
            before.get_html_style(),
            "color:#FF5555;font-weight:bold;text-decoration:underline;"
        );

        let mut code = "x".to_owned();
        Ansi::write_rgb(&mut code, 0x0A_FF_10).unwrap();
        assert_eq!(code, "x\u{1b}[38;2;10;255;16m");
        assert_eq!(code[1..], Ansi::rgb(0x0A_FF_10));
    }

    /// Every declaration of the CSS, in the order they are written.
    #[test]
    fn html_style_of_every_field() {
        let style = Style {
            color: TextColor::parse("#0a0B0c"),
            bold: Some(false),
            italic: Some(true),
            underlined: Some(true),
            strikethrough: Some(true),
            obfuscated: Some(true),
            ..Style::default()
        };
        assert_eq!(
            style.get_html_style(),
            "color:#0A0B0C;font-weight:normal;font-style:italic;\
             text-decoration:underline line-through;filter:blur(2px);"
        );
        assert_eq!(
            Style::default()
                .bold(true)
                .italic(false)
                .obfuscated(false)
                .get_html_style(),
            "font-weight:bold;font-style:normal;"
        );
        // a hex color is at least six digits
        assert_eq!(
            Style::default()
                .color(TextColor::parse("#1234567"))
                .get_html_style(),
            "color:#1234567;"
        );
        assert_eq!(TextColor::from_rgb(0xA).format_value(), "#00000A");
    }

    /// Underline and strikethrough used to be two `text-decoration`
    /// declarations, and the second one replaced the first.
    #[test]
    fn html_style_has_one_text_decoration() {
        let html = |underlined, strikethrough| {
            Style {
                underlined,
                strikethrough,
                ..Style::default()
            }
            .get_html_style()
        };
        assert_eq!(
            html(Some(true), Some(true)),
            "text-decoration:underline line-through;"
        );
        assert_eq!(html(Some(true), Some(false)), "text-decoration:underline;");
        assert_eq!(html(Some(true), None), "text-decoration:underline;");
        assert_eq!(html(None, Some(true)), "text-decoration:line-through;");
        assert_eq!(
            html(Some(false), Some(true)),
            "text-decoration:line-through;"
        );
        assert_eq!(html(Some(false), Some(false)), "text-decoration:none;");
        assert_eq!(html(Some(false), None), "text-decoration:none;");
        assert_eq!(html(None, None), "");
    }
}
