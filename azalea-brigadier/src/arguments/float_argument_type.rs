use super::{ArgumentType, Numeric};
use crate::{context::CommandContext, errors::BuiltInError, string_reader::StringReader};

pub fn float() -> impl ArgumentType {
    Numeric::new(
        StringReader::read_float,
        |found, min| BuiltInError::FloatTooSmall { found, min },
        |found, max| BuiltInError::FloatTooBig { found, max },
        &["0", "1.2", ".5", "-1", "-.5", "-1234.56"],
    )
}
pub fn get_float<S, R>(context: &CommandContext<S, R>, name: &str) -> Option<f32> {
    context
        .argument(name)
        .unwrap()
        .downcast_ref::<f32>()
        .copied()
}
