use std::collections::HashMap;

use proc_macro2::{Literal, TokenStream};
use quote::quote;
use syn::{Ident, Lit, LitInt};

use crate::{
    BlockStateIntegerRepr, PropertyKind, PropertyVariantData, PropertyVariantMeta,
    property::parse::{PropertyData, PropertyDefinition},
};

pub fn generate_properties_code(
    properties: &[PropertyDefinition],
    properties_to_state_ids: &HashMap<String, Vec<PropertyVariantData>>,
    last_state_id: BlockStateIntegerRepr,
) -> TokenStream {
    let mut properties_code = quote! {};
    let mut for_each_property_inner = quote! {};
    for property in properties {
        generate_property_code(
            property,
            properties_to_state_ids,
            last_state_id,
            &mut properties_code,
        );

        let type_name = get_property_type_name(&property.data);
        let type_name_str = type_name.to_string();
        let to_static_str = match &property.data {
            PropertyData::Enum { .. } => quote! { |v| v.to_static_str() },
            PropertyData::Bool { .. } => quote! { |v| #type_name(v).to_static_str() },
        };
        for_each_property_inner.extend(quote! {
            f(#type_name_str, #type_name::try_from_block_state(block_state).map(#to_static_str));
        });
    }

    properties_code.extend(quote! {
        /// Calls `f` with the type name of every property and the value it
        /// has in the given block state, so tests can check every getter
        /// without listing the properties by hand.
        #[cfg(test)]
        pub(crate) fn for_each_property(
            block_state: BlockState,
            mut f: impl FnMut(&'static str, Option<&'static str>),
        ) {
            #for_each_property_inner
        }
    });

    properties_code
}

fn generate_property_code(
    property: &PropertyDefinition,
    properties_to_state_ids: &HashMap<String, Vec<PropertyVariantData>>,
    last_state_id: BlockStateIntegerRepr,
    properties_code: &mut TokenStream,
) {
    let property_struct_name = get_property_type_name(&property.data);

    let mut to_static_str_inner = quote! {};
    let mut from_str_match_inner = quote! {};

    match &property.data {
        PropertyData::Enum { variants, .. } => {
            let mut property_enum_variants = quote! {};
            let mut property_from_number_variants = quote! {};

            for (i, variant) in variants.iter().enumerate() {
                let variant_str = variant.name.value();
                let variant_ident = variant.ident.clone();
                let i_lit = Lit::Int(LitInt::new(&i.to_string(), proc_macro2::Span::call_site()));

                property_enum_variants.extend(quote! {
                    #variant_ident = #i_lit,
                });
                property_from_number_variants.extend(quote! {
                    #i_lit => Self::#variant_ident,
                });
                to_static_str_inner.extend(quote! {
                    Self::#variant_ident => #variant_str,
                });
                from_str_match_inner.extend(quote! {
                    #variant_str => Self::#variant_ident,
                });
            }

            properties_code.extend(quote! {
                #[derive(Clone, Copy, Debug, Eq, PartialEq)]
                pub enum #property_struct_name {
                    #property_enum_variants
                }

                impl From<BlockStateIntegerRepr> for #property_struct_name {
                    fn from(value: BlockStateIntegerRepr) -> Self {
                        match value {
                            #property_from_number_variants
                            _ => panic!("Invalid property value: {value}"),
                        }
                    }
                }
            });
        }
        PropertyData::Bool { .. } => {
            to_static_str_inner.extend(quote! {
                Self(true) => "true",
                Self(false) => "false",
            });
            from_str_match_inner.extend(quote! {
                "true" => Self(true),
                "false" => Self(false),
            });

            properties_code.extend(quote! {
                #[derive(Clone, Copy, Debug, Eq, PartialEq)]
                pub struct #property_struct_name(pub bool);

                impl From<BlockStateIntegerRepr> for #property_struct_name {
                    /// In Minecraft, `0` = `true` and `1` = `false`.
                    fn from(value: BlockStateIntegerRepr) -> Self {
                        match value {
                            0 => Self(true),
                            1 => Self(false),
                            _ => panic!("Invalid property value: {value}"),
                        }
                    }
                }
            });
        }
    }

    let property_values = properties_to_state_ids
        .get(&property_struct_name.to_string())
        .expect("Property values not found for property");

    let try_from_block_state =
        generate_try_from_block_state(&property_struct_name, property_values, last_state_id);

    let value_tokens = match get_property_kind(property_values) {
        PropertyKind::Enum => quote! { Self },
        PropertyKind::Bool => quote! { bool },
    };
    let property_impl = quote! {
        impl Property for #property_struct_name {
            type Value = #value_tokens;

            fn try_from_block_state(block_state: BlockState) -> Option<Self::Value> {
                #try_from_block_state
            }

            fn to_static_str(&self) -> &'static str {
                match self {
                    #to_static_str_inner
                }
            }
        }
        impl FromStr for #property_struct_name {
            type Err = InvalidPropertyError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Ok(match s {
                    #from_str_match_inner
                    _ => return Err(InvalidPropertyError)
                })
            }
        }

        impl std::fmt::Display for #property_struct_name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "{}", self.to_static_str())
            }
        }
    };

    properties_code.extend(property_impl);
}

// generates a match statement or lookup table that's able to convert the
// `block_state` variable to an Option<property value kind>
pub fn generate_try_from_block_state(
    property_struct_name: &Ident,
    property_values: &[PropertyVariantData],
    last_state_id: BlockStateIntegerRepr,
) -> proc_macro2::TokenStream {
    let mut some_block_states_count = 0;
    for variant in property_values {
        some_block_states_count += variant.block_state_ids.len();
    }

    let property_kind = get_property_kind(property_values);

    // do a simpler lookup if there's few block states
    if some_block_states_count > 2048 {
        // create a lookup table with an entry for every block state. An
        // entry is an index into the values that can be returned: 0
        // indicates None, and the variants follow. The entries are packed
        // into as few bits as they fit in, as most of these properties have
        // two or three variants.
        let entry_count = property_values
            .iter()
            .map(|variant| variant.index + 2)
            .max()
            .unwrap();
        let bits_per_entry: usize = match entry_count {
            0..=4 => 2,
            5..=16 => 4,
            17..=256 => 8,
            _ => panic!("{property_struct_name} has too many variants for its lookup table"),
        };
        let entries_per_byte = 8 / bits_per_entry;

        let mut table = vec![0u8; (last_state_id as usize + 1).div_ceil(entries_per_byte)];
        // there's a value for every entry that fits in the bits, so that
        // getting the value of an entry needs no bounds check
        let mut values = vec![quote! { None }; 1 << bits_per_entry];
        for PropertyVariantData {
            block_state_ids,
            ident,
            index: variant_index,
            ..
        } in property_values
        {
            // add 1 since we're offsetting for None
            let entry = variant_index + 1;
            values[entry] = match property_kind {
                PropertyKind::Enum => quote! { Some(#property_struct_name::#ident) },
                PropertyKind::Bool => quote! { Some(#ident) },
            };
            let entry = u8::try_from(entry).unwrap();
            for &block_state_id in block_state_ids {
                let block_state_id = block_state_id as usize;
                table[block_state_id / entries_per_byte] |=
                    entry << (block_state_id % entries_per_byte * bits_per_entry);
            }
        }

        let value_type = match property_kind {
            PropertyKind::Enum => quote! { #property_struct_name },
            PropertyKind::Bool => quote! { bool },
        };
        let value_count = values.len();
        let table_size = table.len();
        // a byte string is a single token, instead of one for every byte
        let table = Literal::byte_string(&table);

        let entry = if entries_per_byte == 1 {
            quote! { TABLE[id] as usize }
        } else {
            let entries_per_byte = Literal::usize_unsuffixed(entries_per_byte);
            let bits_per_entry = Literal::usize_unsuffixed(bits_per_entry);
            let entry_mask = Literal::usize_unsuffixed(value_count - 1);
            quote! {
                (TABLE[id / #entries_per_byte] as usize >> (id % #entries_per_byte * #bits_per_entry))
                    & #entry_mask
            }
        };
        quote! {
            static VALUES: [Option<#value_type>; #value_count] = [#(#values),*];
            static TABLE: &[u8; #table_size] = #table;
            let id = block_state.id() as usize;
            VALUES[#entry]
        }
    } else {
        // ```
        // match state_id {
        //     // this is just an example of how it might look, these state ids are definitely not correct
        //     0 | 3 | 6 => Some(Self::Axis::X),
        //     1 | 4 | 7 => Some(Self::Axis::Y),
        //     2 | 5 | 8 => Some(Self::Axis::Z),
        //     _ => None,
        // }
        // ```

        let mut enum_inner_generated = quote! {};
        for PropertyVariantData {
            block_state_ids,
            ident,
            ..
        } in property_values
        {
            enum_inner_generated.extend(match property_kind {
                PropertyKind::Enum => {
                    quote! { #(#block_state_ids)|* => Some(Self::#ident), }
                }
                PropertyKind::Bool => {
                    quote! { #(#block_state_ids)|* => Some(#ident), }
                }
            });
        }

        quote! {
            match block_state.id() {
                #enum_inner_generated
                _ => None
            }
        }
    }
}

pub fn get_property_kind(property_values: &[PropertyVariantData]) -> PropertyKind {
    property_values
        .first()
        .map(|v| v.kind)
        .unwrap_or(PropertyKind::Enum)
}

pub fn get_property_variant_types(data: &PropertyData) -> Vec<PropertyVariantMeta> {
    match &data {
        PropertyData::Enum { variants, .. } => {
            let mut property_variant_types = Vec::new();

            for (index, variant) in variants.iter().enumerate() {
                let variant_ident = variant.ident.clone();
                property_variant_types.push(PropertyVariantMeta {
                    ident: variant_ident,
                    index,
                });
            }

            property_variant_types
        }
        PropertyData::Bool { .. } => {
            vec![
                PropertyVariantMeta {
                    ident: Ident::new("true", proc_macro2::Span::call_site()),
                    index: 0,
                },
                PropertyVariantMeta {
                    ident: Ident::new("false", proc_macro2::Span::call_site()),
                    index: 1,
                },
            ]
        }
    }
}

/// Returns either `bool` or the enum name.
pub fn get_property_value_type(data: &PropertyData) -> Ident {
    match data {
        PropertyData::Enum { enum_name, .. } => enum_name.clone(),
        PropertyData::Bool { .. } => Ident::new("bool", proc_macro2::Span::call_site()),
    }
}
/// Returns the enum or struct name of the property.
fn get_property_type_name(data: &PropertyData) -> Ident {
    match data {
        PropertyData::Enum { enum_name, .. } => enum_name.clone(),
        PropertyData::Bool { struct_name } => struct_name.clone(),
    }
}

pub fn make_property_struct_names_to_names(
    properties: &[PropertyDefinition],
) -> HashMap<String, String> {
    let mut property_struct_names_to_names = HashMap::new();

    for property in properties {
        if let PropertyData::Enum { enum_name, .. } = &property.data {
            let property_struct_name = enum_name.clone();

            property_struct_names_to_names.insert(
                property_struct_name.to_string(),
                property.name.clone().value(),
            );
        }
    }

    property_struct_names_to_names
}
