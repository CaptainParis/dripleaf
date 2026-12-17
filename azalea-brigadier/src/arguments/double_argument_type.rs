use super::{ArgumentType, Numeric};
use crate::{context::CommandContext, errors::BuiltInError, string_reader::StringReader};

pub fn double() -> impl ArgumentType {
    Numeric::new(
        StringReader::read_double,
        |found, min| BuiltInError::DoubleTooSmall { found, min },
        |found, max| BuiltInError::DoubleTooBig { found, max },
        &["0", "1.2", ".5", "-1", "-.5", "-1234.56"],
    )
}
pub fn get_double<S, R>(context: &CommandContext<S, R>, name: &str) -> Option<f64> {
    context
        .argument(name)
        .unwrap()
        .downcast_ref::<f64>()
        .copied()
}
