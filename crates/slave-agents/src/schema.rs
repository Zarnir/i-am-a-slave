//! Thin wrapper over `jsonschema::Validator` so the rest of `slave-agents` can
//! treat schema validation as a single concrete `CompiledSchema` type with our
//! own error variants.

use crate::error::AgentsError;
use serde_json::Value;

/// A pre-compiled JSON schema, ready to validate instances.
pub struct CompiledSchema(jsonschema::Validator);

impl std::fmt::Debug for CompiledSchema {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompiledSchema").finish()
    }
}

/// Compile a JSON schema document into a `CompiledSchema`.
pub fn compile(value: &Value) -> Result<CompiledSchema, AgentsError> {
    jsonschema::validator_for(value)
        .map(CompiledSchema)
        .map_err(|e| AgentsError::SchemaCompile(e.to_string()))
}

/// Validate `instance` against `schema`. Returns `SchemaInvalid` with a concise
/// human-readable summary of up to the first 5 errors (message + JSON path).
pub fn validate(schema: &CompiledSchema, instance: &Value) -> Result<(), AgentsError> {
    let mut messages: Vec<String> = schema
        .0
        .iter_errors(instance)
        .take(5)
        .map(|e| format!("{} at {}", e, e.instance_path))
        .collect();

    if messages.is_empty() {
        Ok(())
    } else {
        if schema.0.iter_errors(instance).count() > messages.len() {
            messages.push("…(more errors omitted)".to_string());
        }
        Err(AgentsError::SchemaInvalid(messages.join("; ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn person_schema() -> Value {
        json!({
            "type": "object",
            "required": ["name", "age"],
            "properties": {
                "name": {"type": "string"},
                "age":  {"type": "integer", "minimum": 0}
            }
        })
    }

    #[test]
    fn compile_succeeds_for_valid_schema() {
        let s = compile(&person_schema()).expect("compile");
        let dbg = format!("{:?}", s);
        assert!(dbg.contains("CompiledSchema"));
    }

    #[test]
    fn compile_fails_for_invalid_schema() {
        let bad = json!({ "type": "not-a-real-type" });
        let err = compile(&bad).unwrap_err();
        assert!(matches!(err, AgentsError::SchemaCompile(_)), "got {err:?}");
    }

    #[test]
    fn validate_positive() {
        let s = compile(&person_schema()).unwrap();
        let inst = json!({ "name": "Ada", "age": 36 });
        validate(&s, &inst).expect("should validate");
    }

    #[test]
    fn validate_negative_missing_field() {
        let s = compile(&person_schema()).unwrap();
        let inst = json!({ "name": "Ada" });
        let err = validate(&s, &inst).unwrap_err();
        match err {
            AgentsError::SchemaInvalid(msg) => {
                assert!(!msg.is_empty(), "summary should be non-empty");
            }
            other => panic!("expected SchemaInvalid, got {other:?}"),
        }
    }

    #[test]
    fn validate_negative_wrong_type() {
        let s = compile(&person_schema()).unwrap();
        let inst = json!({ "name": "Ada", "age": "thirty-six" });
        let err = validate(&s, &inst).unwrap_err();
        assert!(matches!(err, AgentsError::SchemaInvalid(_)));
    }
}
