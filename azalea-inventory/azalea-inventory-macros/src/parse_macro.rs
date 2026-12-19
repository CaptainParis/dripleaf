use syn::{
    Attribute, Error, Ident, LitInt, Token, Type, braced,
    parse::{Parse, ParseStream, Result},
};

/// An identifier, colon, and number
/// `craft_result: 1`
pub struct Field {
    pub name: Ident,
    pub length: usize,
}

/// A field of a menu that isn't a slot: an identifier, colon, and type
/// `disabled_slots: [bool; 9]`
///
/// It has to implement `Default`, `Clone` and `Debug`.
pub struct DataField {
    pub name: Ident,
    pub ty: Box<Type>,
}

/// Either kind of field in a menu's braces.
enum AnyField {
    Slots(Field),
    Data(DataField),
}
impl Parse for AnyField {
    fn parse(input: ParseStream) -> Result<Self> {
        let name = input.parse::<Ident>()?;
        let _ = input.parse::<Token![:]>()?;
        Ok(if input.peek(LitInt) {
            let length = input.parse::<LitInt>()?.base10_parse()?;
            AnyField::Slots(Field { name, length })
        } else {
            AnyField::Data(DataField {
                name,
                ty: input.parse()?,
            })
        })
    }
}

/// An identifier and a list of `Field` in curly brackets
/// ```rust,ignore
/// Player {
///     craft_result: 1,
///     ...
/// }
/// ```
///
/// A menu that doesn't show the player's inventory (vanilla's lectern) is
/// marked with `#[no_player_inventory]`.
pub struct Menu {
    /// The menu name, e.g. `Player`
    pub name: Ident,
    /// The slots, in protocol order.
    pub fields: Vec<Field>,
    /// The fields that aren't slots.
    pub data_fields: Vec<DataField>,
    /// Whether the menu has no player inventory slots, so none are added
    /// implicitly.
    pub no_player_inventory: bool,
}
impl Menu {
    /// The slots of the player's inventory in this menu, if it has them.
    pub fn player_field(&self) -> Option<&Field> {
        self.fields
            .iter()
            .find(|f| f.name == "inventory" || f.name == "player")
    }
}

impl Parse for Menu {
    fn parse(input: ParseStream) -> Result<Self> {
        let mut no_player_inventory = false;
        for attr in input.call(Attribute::parse_outer)? {
            if attr.path().is_ident("no_player_inventory") {
                no_player_inventory = true;
            } else {
                return Err(Error::new_spanned(
                    attr,
                    "unknown menu attribute, expected `#[no_player_inventory]`",
                ));
            }
        }
        let name = input.parse::<Ident>()?;

        let content;
        braced!(content in input);
        let mut fields = Vec::new();
        let mut data_fields = Vec::new();
        for field in content.parse_terminated(AnyField::parse, Token![,])? {
            match field {
                AnyField::Slots(field) => fields.push(field),
                AnyField::Data(field) => data_fields.push(field),
            }
        }

        let menu = Self {
            name,
            fields,
            data_fields,
            no_player_inventory,
        };
        if no_player_inventory && let Some(field) = menu.player_field() {
            return Err(Error::new_spanned(
                &field.name,
                "a `#[no_player_inventory]` menu can't have player inventory slots",
            ));
        }
        Ok(menu)
    }
}

/// A list of `Menu`s
/// ```rust,ignore
/// Player {
///     craft_result: 1,
///     ...
/// },
/// ...
/// ```
pub struct DeclareMenus {
    pub menus: Vec<Menu>,
}
impl Parse for DeclareMenus {
    fn parse(input: ParseStream) -> Result<Self> {
        let menus = input
            .parse_terminated(Menu::parse, Token![,])?
            .into_iter()
            .collect();
        Ok(Self { menus })
    }
}
