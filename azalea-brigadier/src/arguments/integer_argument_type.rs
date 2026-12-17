use super::{ArgumentType, Numeric};
use crate::{context::CommandContext, errors::BuiltInError, string_reader::StringReader};

pub fn integer() -> impl ArgumentType {
    Numeric::new(
        StringReader::read_int,
        |found, min| BuiltInError::IntegerTooSmall { found, min },
        |found, max| BuiltInError::IntegerTooBig { found, max },
        &["0", "123", "-123"],
    )
}
pub fn get_integer<S, R>(context: &CommandContext<S, R>, name: &str) -> Option<i32> {
    context
        .argument(name)
        .unwrap()
        .downcast_ref::<i32>()
        .copied()
}
