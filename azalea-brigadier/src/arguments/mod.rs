mod argument_type;
pub mod bool_argument_type;
pub mod double_argument_type;
pub mod float_argument_type;
pub mod integer_argument_type;
pub mod long_argument_type;
pub mod string_argument_type;

use std::{any::Any, sync::Arc};

pub use argument_type::ArgumentType;

use crate::{
    errors::{BuiltInError, CommandSyntaxError},
    string_reader::StringReader,
};

pub(crate) struct Numeric<T> {
    minimum: Option<T>,
    maximum: Option<T>,
    read: fn(&mut StringReader) -> Result<T, CommandSyntaxError>,
    too_small: fn(T, T) -> BuiltInError,
    too_big: fn(T, T) -> BuiltInError,
    examples: &'static [&'static str],
}

impl<T: PartialOrd + Copy + Send + Sync + 'static> Numeric<T> {
    pub(crate) fn new(
        read: fn(&mut StringReader) -> Result<T, CommandSyntaxError>,
        too_small: fn(T, T) -> BuiltInError,
        too_big: fn(T, T) -> BuiltInError,
        examples: &'static [&'static str],
    ) -> Self {
        Self {
            minimum: None,
            maximum: None,
            read,
            too_small,
            too_big,
            examples,
        }
    }
}

impl<T: PartialOrd + Copy + Send + Sync + 'static> ArgumentType for Numeric<T> {
    fn parse(&self, reader: &mut StringReader) -> Result<Arc<dyn Any>, CommandSyntaxError> {
        let start = reader.cursor;
        let result = (self.read)(reader)?;
        if let Some(minimum) = self.minimum
            && result < minimum
        {
            reader.cursor = start;
            return Err((self.too_small)(result, minimum).create_with_context(reader));
        }
        if let Some(maximum) = self.maximum
            && result > maximum
        {
            reader.cursor = start;
            return Err((self.too_big)(result, maximum).create_with_context(reader));
        }
        Ok(Arc::new(result))
    }

    fn examples(&self) -> Vec<String> {
        self.examples.iter().map(|s| (*s).to_owned()).collect()
    }
}
