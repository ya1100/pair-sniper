use anyhow::Result;
use core_types::{Token, ValidationStatus};

pub fn quick_validate(_t: &Token) -> Result<ValidationStatus> {
    Ok(ValidationStatus::Passed { score: 80 })
}