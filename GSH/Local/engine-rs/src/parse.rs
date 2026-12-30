//! Decode structured Gemma tool calls without interpreting or rewriting user intent.
use serde_json::{Map, Value};

#[derive(Clone, Debug, PartialEq)]
pub struct ParsedCall {
    pub name: String,
    pub args: Map<String, Value>,
}

/// Prevent untrusted observations/prompts from breaking Gemma-4 `<|...|>` delimiters.
pub fn literal(s: &str) -> String {
    s.replace("<|", "＜|").replace("|>", "|＞")
}

/// Close an interrupted Gemma-4 `<|channel>thought` or `<|tool_call>` block cleanly.
pub fn close_open_tag(open_tag: &str) -> &'static str {
    match open_tag {
        "think" => "\n<channel|>\n",
        "call" => "<tool_call|>\n",
        _ => "",
    }
}

struct Cursor<'a> {
    s: &'a str,
    i: usize,
}

impl<'a> Cursor<'a> {
    fn rest(&self) -> &'a str {
        &self.s[self.i..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn skip_ws(&mut self) {
        while let Some(c) = self.peek() {
            if c.is_whitespace() {
                self.i += c.len_utf8();
            } else {
                break;
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.rest().starts_with("<|\"|>") {
            self.i += 5;
            let Some(rel) = self.rest().find("<|\"|>") else {
                return Err("Unterminated Gemma string literal.".into());
            };
            let val = self.rest()[..rel].to_string();
            self.i += rel + 5;
            return Ok(val);
        }
        if self.peek() == Some('"') {
            let mut stream = serde_json::Deserializer::from_str(self.rest()).into_iter::<String>();
            let value = stream.next().ok_or("Expected quoted string")?.map_err(|e| e.to_string())?;
            self.i += stream.byte_offset();
            return Ok(value);
        }
        Err("Expected string.".into())
    }

    fn parse_value(&mut self) -> Result<Value, String> {
        self.skip_ws();
        if self.i >= self.s.len() {
            return Err("Unexpected end of arguments.".into());
        }
        if self.rest().starts_with("<|\"|>") || self.peek() == Some('"') {
            return Ok(Value::String(self.parse_string()?));
        }
        if self.peek() == Some('{') {
            return Ok(Value::Object(self.parse_object()?));
        }
        if self.peek() == Some('[') {
            return Ok(Value::Array(self.parse_array()?));
        }
        let start = self.i;
        while let Some(c) = self.peek() {
            if c == ',' || c == '}' || c == ']' || c.is_whitespace() {
                break;
            }
            self.i += c.len_utf8();
        }
        let tok = &self.s[start..self.i];
        match tok {
            "true" => Ok(Value::Bool(true)),
            "false" => Ok(Value::Bool(false)),
            "null" => Ok(Value::Null),
            "" => Err("Invalid token in Gemma call.".into()),
            _ => {
                if let Some(num) = serde_json::from_str::<serde_json::Number>(tok.strip_prefix('+').unwrap_or(tok)).ok() {
                    Ok(Value::Number(num))
                } else {
                    Ok(Value::String(tok.to_string()))
                }
            }
        }
    }

    fn parse_array(&mut self) -> Result<Vec<Value>, String> {
        self.i += 1; // '['
        let mut arr = Vec::new();
        self.skip_ws();
        if self.peek() == Some(']') {
            self.i += 1;
            return Ok(arr);
        }
        loop {
            arr.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(',') => {
                    self.i += 1;
                    self.skip_ws();
                    if self.peek() == Some(']') {
                        self.i += 1;
                        return Ok(arr);
                    }
                }
                Some(']') => {
                    self.i += 1;
                    return Ok(arr);
                }
                _ => return Err("Expected , or ] in array.".into()),
            }
        }
    }

    fn parse_object(&mut self) -> Result<Map<String, Value>, String> {
        self.i += 1; // '{'
        let mut obj = Map::new();
        self.skip_ws();
        if self.peek() == Some('}') {
            self.i += 1;
            return Ok(obj);
        }
        loop {
            self.skip_ws();
            let key = if self.rest().starts_with("<|\"|>") || self.peek() == Some('"') {
                self.parse_string()?
            } else {
                let start = self.i;
                while let Some(c) = self.peek() {
                    if c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-' {
                        self.i += c.len_utf8();
                    } else {
                        break;
                    }
                }
                self.s[start..self.i].to_string()
            };
            if key.is_empty() {
                return Err("Expected argument key.".into());
            }
            self.skip_ws();
            if self.peek() != Some(':') {
                return Err(format!("Expected : after key {key}"));
            }
            self.i += 1;
            let val = self.parse_value()?;
            if obj.insert(key.clone(), val).is_some() {
                return Err(format!("Duplicate argument: {key}"));
            }
            self.skip_ws();
            match self.peek() {
                Some(',') => {
                    self.i += 1;
                    self.skip_ws();
                    if self.peek() == Some('}') {
                        self.i += 1;
                        return Ok(obj);
                    }
                }
                Some('}') => {
                    self.i += 1;
                    return Ok(obj);
                }
                _ => return Err("Expected , or } in object.".into()),
            }
        }
    }
}

/// Parse Gemma-4 canonical `call:NAME{k:<|"|>v<|"|>,n:1,arr:[...]}` or bare `call:NAME`.
pub fn parse_gemma_call(body: &str) -> Result<Option<ParsedCall>, String> {
    let s = body.trim();
    let Some(rest) = s.strip_prefix("call:") else {
        return Ok(None);
    };
    let name_len = rest
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'.' || *b == b'-')
        .count();
    if name_len == 0 {
        return Ok(None);
    }
    let name = rest[..name_len].to_string();
    let after_name = &rest[name_len..];
    let after_ws = after_name.trim_start();
    if after_ws.is_empty() {
        return Ok(Some(ParsedCall { name, args: Map::new() }));
    }
    if !after_ws.starts_with('{') {
        return Ok(None);
    }
    let mut cur = Cursor { s: after_ws, i: 0 };
    let args = cur.parse_object()?;
    cur.skip_ws();
    if cur.i != cur.s.len() {
        return Err("Trailing tokens in Gemma tool call.".into());
    }
    Ok(Some(ParsedCall { name, args }))
}

/// Accept only declared tool names. GSH validates the original arguments and
/// returns errors under the same tool name that the model used.
pub fn parse_call(body: &str, tools: &[Value]) -> Result<ParsedCall, String> {
    let call = parse_gemma_call(body)?.ok_or("Expected call:NAME{...}.")?;
    if !tools.iter().any(|tool| tool["name"] == call.name) {
        let names: Vec<_> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        return Err(format!("Unknown tool {}. Available: {}", call.name, names.join(", ")));
    }
    Ok(call)
}
