use super::{ArgumentType, Numeric};
use crate::{context::CommandContext, errors::BuiltInError, string_reader::StringReader};

pub fn long() -> impl ArgumentType {
    Numeric::new(
        StringReader::read_long,
        |found, min| BuiltInError::LongTooSmall { found, min },
        |found, max| BuiltInError::LongTooBig { found, max },
        &["0", "123", "-123"],
    )
}
pub fn get_long<S, R>(context: &CommandContext<S, R>, name: &str) -> Option<i64> {
    context
        .argument(name)
        .unwrap()
        .downcast_ref::<i64>()
        .copied()
}
