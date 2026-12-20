//! Require a one-to-one mapping from wire object members to decoded fields.
use crate::{Result, invalid};
use serde_json::Value;

fn members(value: &Value) -> usize {
    match value {
        Value::Object(map) => map.len() + map.values().map(members).sum::<usize>(),
        Value::Array(items) => items.iter().map(members).sum(),
        _ => 0,
    }
}

/// Decode a JSON document without accepting duplicate (including escaped)
/// member names. This also prevents objects masquerading as serde_json's
/// private arbitrary-precision number representation.
pub fn parse_json(input: &[u8]) -> Result<Value> {
    // In valid JSON each colon outside a string introduces exactly one
    // object member. Count before decoding because Value overwrites duplicate
    // keys. Let serde_json handle all syntax, escapes and depth validation.
    let (mut quoted, mut escaped) = (false, false);
    let (mut fields, mut items) = (0, 0);
    for &byte in input {
        match byte {
            _ if escaped => escaped = false,
            b'\\' if quoted => escaped = true,
            b'"' => quoted = !quoted,
            b':' if !quoted => fields += 1,
            b'[' | b'{' | b',' if !quoted => items += 1,
            _ => {}
        }
    }
    // Bound allocation even for tiny values like a multi-million element
    // array of zeroes that still fits under the structured file byte limit.
    if items > 250_000 {
        return Err(invalid("JSON exceeds 250000 containers and separators"));
    }
    let value = serde_json::from_slice(input)?;
    if fields != members(&value) {
        return Err(invalid("duplicate or reserved JSON key"));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_escapes_nested_scopes_and_large_numbers() -> Result<()> {
        let v = serde_json::json!([{"a:":"\\\":,{["},{"a:":{"a:":"\\"}}]);
        assert_eq!(parse_json(&serde_json::to_vec(&v)?)?, v);
        let number = "987654321098765432109876543210";
        assert_eq!(parse_json(number.as_bytes())?.to_string(), number);
        assert!(parse_json(br#"{"$serde_json::private::Number":"1"}"#).is_err());
        Ok(())
    }

    #[test]
    fn bounds_large_arrays_before_allocation() {
        let array = format!("[{}0]", "0,".repeat(250_000));
        assert!(matches!(
            parse_json(array.as_bytes()),
            Err(crate::Error::Invalid(_))
        ));
    }
}
