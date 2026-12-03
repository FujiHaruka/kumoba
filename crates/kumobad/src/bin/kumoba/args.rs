use serde_json::{Map, Value};
use std::io::Read;

#[derive(Debug, PartialEq, Eq)]
pub enum Payload {
    Bytes(Vec<u8>),
    File(std::path::PathBuf),
    Stdin,
}

fn payload(value: &str) -> Result<Payload, String> {
    if value == "@-" {
        return Ok(Payload::Stdin);
    }
    if let Some(literal) = value.strip_prefix("@@") {
        return Ok(Payload::Bytes(format!("@{literal}").into_bytes()));
    }
    if let Some(path) = value.strip_prefix('@') {
        std::fs::File::open(path)
            .map_err(|error| format!("cannot read {}: {error}", said_path(path)))?;
        return Ok(Payload::File(path.into()));
    }
    Ok(Payload::Bytes(value.as_bytes().to_vec()))
}

#[derive(Debug, Default)]
pub struct Mistake {
    pub message: String,
    pub suggestion: Option<String>,
}

impl From<String> for Mistake {
    fn from(message: String) -> Self {
        Self {
            message,
            suggestion: None,
        }
    }
}

impl From<&str> for Mistake {
    fn from(message: &str) -> Self {
        message.to_string().into()
    }
}

pub fn distance(left: &str, right: &str) -> usize {
    let a: Vec<char> = left.chars().collect();
    let b: Vec<char> = right.chars().collect();
    let mut table = vec![vec![0; b.len() + 1]; a.len() + 1];
    for (i, row) in table.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in table[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut best = (table[i - 1][j] + 1)
                .min(table[i][j - 1] + 1)
                .min(table[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(table[i - 2][j - 2] + 1);
            }
            table[i][j] = best;
        }
    }
    table[a.len()][b.len()]
}

pub fn closest<'a>(word: &str, candidates: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let length = word.chars().count();
    let limit = (length / 4).max(1);
    candidates
        .into_iter()
        .filter_map(|candidate| {
            let prefix = (length >= 3 && candidate.starts_with(word))
                || (candidate.chars().count() >= 3 && word.starts_with(candidate));
            let far = distance(word, candidate);
            (prefix || far <= limit).then_some((!prefix, far, candidate))
        })
        .min()
        .map(|(_, _, candidate)| candidate)
}

#[derive(Default)]
pub struct Parsed {
    pub values: Map<String, Value>,
    pub bytes: Option<Payload>,
    pub help: bool,
    pub quiet: bool,
    pub json: bool,
    pub open: bool,
    pub output: Option<String>,
}

pub fn camel(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut characters = name.chars().peekable();
    while let Some(character) = characters.next() {
        match characters.peek() {
            Some(next)
                if character == '-' && (next.is_ascii_lowercase() || next.is_ascii_digit()) =>
            {
                out.extend(next.to_uppercase());
                characters.next();
            }
            _ => out.push(character),
        }
    }
    out
}

const BOOLEAN_WORDS: [&str; 6] = ["true", "1", "yes", "false", "0", "no"];

pub fn plain(token: &str) -> bool {
    (1..=64).contains(&token.len())
        && token
            .chars()
            .all(|each| each.is_ascii_alphanumeric() || "_./:-".contains(each))
}

pub fn said_path(path: &str) -> &str {
    let plain = (1..=4096).contains(&path.len())
        && path
            .chars()
            .all(|each| each.is_ascii_alphanumeric() || "_./:-".contains(each));
    if plain { path } else { "..." }
}

pub fn said(token: &str) -> &str {
    if plain(token) { token } else { "..." }
}

fn secret(name: &str) -> bool {
    let head: String = name
        .split('.')
        .next()
        .unwrap_or_default()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    let head = head.to_ascii_lowercase();
    head == "env" || head == "secrets"
}

fn shown(name: &str, value: &str) -> String {
    if secret(name) || !plain(value) {
        format!("{name}=...")
    } else {
        format!("{name}={value}")
    }
}

fn got(name: &str, value: &str) -> String {
    if secret(name) || !plain(value) {
        String::new()
    } else {
        format!(", got {value}")
    }
}

fn not_json(name: &str) -> String {
    format!("{name}: not valid JSON")
}

pub fn quote(token: &str) -> String {
    let plain = !token.is_empty()
        && token
            .chars()
            .all(|each| each.is_ascii_alphanumeric() || "_@%+=:,./-".contains(each));
    if plain {
        token.to_string()
    } else {
        format!("'{}'", token.replace('\'', "'\\''"))
    }
}

pub fn kebab(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    for character in name.chars() {
        if character.is_uppercase() {
            out.push('-');
            out.extend(character.to_lowercase());
        } else {
            out.push(character);
        }
    }
    out
}

pub fn types(schema: &Value) -> Vec<&str> {
    match schema.get("type") {
        Some(Value::String(kind)) => vec![kind.as_str()],
        Some(Value::Array(kinds)) => kinds.iter().filter_map(Value::as_str).collect(),
        _ if schema.get("enum").is_some() => vec!["string"],
        _ => vec![],
    }
}

fn primary(schema: &Value) -> &str {
    types(schema)
        .into_iter()
        .find(|kind| *kind != "null")
        .unwrap_or("string")
}

fn property<'a>(root: &'a Value, path: &[String]) -> Option<&'a Value> {
    let mut schema = root;
    for name in path {
        schema = schema.get("properties")?.get(name)?;
    }
    Some(schema)
}

fn read_source(value: &str) -> Result<Vec<u8>, String> {
    if value == "@-" {
        let mut bytes = Vec::new();
        std::io::stdin()
            .read_to_end(&mut bytes)
            .map_err(|error| format!("cannot read stdin: {error}"))?;
        return Ok(bytes);
    }
    if let Some(literal) = value.strip_prefix("@@") {
        return Ok(format!("@{literal}").into_bytes());
    }
    if let Some(path) = value.strip_prefix('@') {
        return std::fs::read(path)
            .map_err(|error| format!("cannot read {}: {error}", said_path(path)));
    }
    Ok(value.as_bytes().to_vec())
}

fn text(value: &str) -> Result<String, String> {
    String::from_utf8(read_source(value)?).map_err(|_| "argument file is not UTF-8".to_string())
}

fn scalar(schema: &Value, raw: &str, name: &str) -> Result<Value, String> {
    if raw == "null" && types(schema).contains(&"null") {
        return Ok(Value::Null);
    }
    let invalid = |kind: &str| format!("{name} must be {kind}{}", got(name, raw));
    match primary(schema) {
        "integer" => raw
            .parse::<i64>()
            .map(Value::from)
            .map_err(|_| invalid("an integer")),
        "number" => raw
            .parse::<f64>()
            .map(Value::from)
            .map_err(|_| invalid("a number")),
        "boolean" => match raw {
            "true" | "1" | "yes" => Ok(Value::Bool(true)),
            "false" | "0" | "no" => Ok(Value::Bool(false)),
            _ => Err(invalid("true or false")),
        },
        _ => {
            if let Some(Value::Array(allowed)) = schema.get("enum")
                && !allowed.iter().any(|value| value == raw)
            {
                let names: Vec<String> = allowed
                    .iter()
                    .map(|value| {
                        value
                            .as_str()
                            .map_or_else(|| value.to_string(), str::to_string)
                    })
                    .collect();
                return Err(format!("{name} must be one of {}", names.join(", ")));
            }
            Ok(Value::String(raw.to_string()))
        }
    }
}

fn coerce(schema: &Value, raw: &str, name: &str, current: Option<&Value>) -> Result<Value, String> {
    let kind = primary(schema);
    if kind == "object" && !raw.starts_with('@') && !raw.trim_start().starts_with('{') {
        let Some((key, value)) = raw.split_once('=') else {
            return Err(format!(
                "{name} takes JSON or key=value pairs{}",
                got(name, raw)
            ));
        };
        let mut map = match current {
            Some(Value::Object(existing)) => existing.clone(),
            _ => Map::new(),
        };
        map.insert(key.to_string(), Value::String(text(value)?));
        return Ok(Value::Object(map));
    }
    let raw = text(raw)?;
    match kind {
        "array" => {
            if raw.trim_start().starts_with('[') {
                return serde_json::from_str(&raw).map_err(|_| not_json(name));
            }
            let items = schema.get("items").cloned().unwrap_or(Value::Null);
            if matches!(primary(&items), "object" | "array") {
                return Err(format!("{name} takes a JSON array"));
            }
            let mut values = match current {
                Some(Value::Array(existing)) => existing.clone(),
                _ => Vec::new(),
            };
            for part in raw
                .split([',', '\n'])
                .map(str::trim)
                .filter(|part| !part.is_empty())
            {
                values.push(scalar(&items, part, name)?);
            }
            Ok(Value::Array(values))
        }
        "object" => serde_json::from_str(&raw).map_err(|_| not_json(name)),
        _ => scalar(schema, &raw, name),
    }
}

fn short_list(schema: &Value, values: &Map<String, Value>, prefix: &str) -> Option<String> {
    for (name, property) in schema.get("properties")?.as_object()? {
        let dotted = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}.{name}")
        };
        match values.get(name) {
            Some(Value::Array(items)) => {
                if let Some(min) = property.get("minItems").and_then(Value::as_u64)
                    && u64::try_from(items.len()).unwrap_or(u64::MAX) < min
                {
                    let noun = if min == 1 { "value" } else { "values" };
                    return Some(format!("{} needs at least {min} {noun}", kebab(&dotted)));
                }
            }
            Some(Value::Object(nested)) => {
                if let Some(error) = short_list(property, nested, &dotted) {
                    return Some(error);
                }
            }
            _ => {}
        }
    }
    None
}

fn insert(values: &mut Map<String, Value>, path: &[String], value: Value) {
    let (last, parents) = path.split_last().expect("non-empty path");
    let mut target = values;
    for name in parents {
        let entry = target
            .entry(name.clone())
            .or_insert_with(|| Value::Object(Map::new()));
        if !entry.is_object() {
            *entry = Value::Object(Map::new());
        }
        target = entry.as_object_mut().expect("object");
    }
    target.insert(last.clone(), value);
}

fn get<'a>(values: &'a Map<String, Value>, path: &[String]) -> Option<&'a Value> {
    let (last, parents) = path.split_last()?;
    let mut target = values;
    for name in parents {
        target = target.get(name)?.as_object()?;
    }
    target.get(last)
}

pub struct Command<'a> {
    pub spec: &'a Value,
    pub schema: &'a Value,
    pub bytes_field: Option<&'a str>,
}

impl<'a> Command<'a> {
    pub fn new(spec: &'a Value) -> Self {
        let bytes_field = spec["in"]
            .as_object()
            .and_then(|locations| locations.iter().find(|(_, place)| *place == "bytes"))
            .map(|(name, _)| name.as_str());
        Self {
            spec,
            schema: &spec["inputSchema"],
            bytes_field,
        }
    }

    fn path_of(&self, key: &str) -> Option<Vec<String>> {
        let path: Vec<String> = key.split('.').map(camel).collect();
        property(self.schema, &path).map(|_| path)
    }

    fn set(&self, parsed: &mut Parsed, path: &[String], raw: &str) -> Result<(), String> {
        let name = path.join(".");
        if self.bytes_field == Some(name.as_str()) {
            parsed.bytes = Some(payload(raw)?);
            return Ok(());
        }
        let schema = property(self.schema, path).expect("known property");
        let value = coerce(schema, raw, &kebab(&name), get(&parsed.values, path))?;
        insert(&mut parsed.values, path, value);
        Ok(())
    }

    fn names(&self) -> Vec<String> {
        fn walk(schema: &Value, prefix: &str, out: &mut Vec<String>) {
            let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
                return;
            };
            for (name, property) in properties {
                let dotted = format!("{prefix}{}", kebab(name));
                walk(property, &format!("{dotted}."), out);
                out.push(dotted);
            }
        }
        let mut out = Vec::new();
        walk(self.schema, "", &mut out);
        out.sort_unstable();
        out
    }

    fn unknown_key(&self, key: &str, shape: impl Fn(&str) -> String) -> Option<String> {
        let names = self.names();
        closest(key, names.iter().map(String::as_str))
            .map(|name| format!("did you mean `{}`?", shape(name)))
    }

    fn extra_positional(
        &self,
        tokens: &[String],
        at: usize,
        echo: &[String],
        positional: &[&str],
        parsed: &Parsed,
    ) -> Mistake {
        let token = &tokens[at];
        let named = plain(token).then_some(token.as_str());
        let command = self.spec["name"].as_str().unwrap_or("");
        let rest = self.spec["rest"].as_str();
        let trailing = rest
            .filter(|_| !tokens.iter().any(|each| each == "--"))
            .map(|_| {
                let mut line = vec!["kumoba".to_string(), command.to_string()];
                line.extend_from_slice(echo);
                line.push("--".into());
                line.push(named.unwrap_or("...").to_string());
                if named.is_some() && at + 1 < tokens.len() {
                    line.push("...".into());
                }
                let line: Vec<String> = line.iter().map(|each| quote(each)).collect();
                format!("did you mean `{}`?", line.join(" "))
            });
        if !positional.is_empty() {
            let takes: Vec<String> = positional.iter().map(|name| format!("<{name}>")).collect();
            let what = named.map_or_else(
                || "unexpected positional value".to_string(),
                |token| format!("unexpected argument {token}"),
            );
            return Mistake {
                message: format!("{what}: {command} takes only {}", takes.join(" ")),
                suggestion: trailing,
            };
        }
        let message = match named {
            Some(token) => format!("{command} takes no positional value, got {token}"),
            None => format!("{command} takes no positional value"),
        };
        if trailing.is_some() {
            return Mistake {
                message,
                suggestion: trailing,
            };
        }
        let guess = self.schema["required"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .find(|name| {
                Some(*name) != rest
                    && self.bytes_field != Some(*name)
                    && !parsed.values.contains_key(*name)
            });
        Mistake {
            message,
            suggestion: guess.map(|name| format!("did you mean `{}`?", shown(&kebab(name), token))),
        }
    }

    pub fn parse(&self, tokens: &[String]) -> Result<Parsed, Mistake> {
        let mut parsed = Parsed::default();
        let (before, rest) = match tokens.iter().position(|token| token == "--") {
            Some(index) => (&tokens[..index], Some(&tokens[index + 1..])),
            None => (tokens, None),
        };
        let positional: Vec<&str> = self.spec["positional"]
            .as_array()
            .map(|names| names.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let mut next_positional = 0;
        let mut index = 0;
        let mut echo: Vec<String> = Vec::new();
        while index < before.len() {
            let token = &before[index];
            index += 1;
            match token.as_str() {
                "--help" | "-h" => {
                    parsed.help = true;
                    echo.push(token.clone());
                    continue;
                }
                "--quiet" | "-q" => {
                    parsed.quiet = true;
                    echo.push(token.clone());
                    continue;
                }
                "--json" => {
                    parsed.json = true;
                    echo.push(token.clone());
                    continue;
                }
                "--open" => {
                    parsed.open = true;
                    echo.push(token.clone());
                    continue;
                }
                "--output" | "-o" => {
                    let file = before.get(index).ok_or("--output needs a file path")?;
                    parsed.output = Some(file.clone());
                    echo.extend([token.clone(), said(file).to_string()]);
                    index += 1;
                    continue;
                }
                "--args" => {
                    let raw = text(before.get(index).ok_or("--args needs a JSON object")?)?;
                    index += 1;
                    let Value::Object(object) =
                        serde_json::from_str(&raw).map_err(|_| not_json("--args"))?
                    else {
                        return Err("--args must be a JSON object".into());
                    };
                    parsed.values.extend(object);
                    echo.extend([token.clone(), "...".to_string()]);
                    continue;
                }
                _ => {}
            }
            if let Some(file) = token.strip_prefix("--output=") {
                parsed.output = Some(file.to_string());
                echo.push(format!("--output={}", said(file)));
                continue;
            }
            if let Some(flag) = token.strip_prefix("--") {
                let (key, inline) = match flag.split_once('=') {
                    Some((key, value)) => (key, Some(value.to_string())),
                    None => (flag, None),
                };
                let Some(path) = self.path_of(key) else {
                    return Err(Mistake {
                        message: if plain(key) {
                            format!("unknown option --{key}")
                        } else {
                            "unknown option".to_string()
                        },
                        suggestion: self.unknown_key(key, |name| format!("--{name}")),
                    });
                };
                let schema = property(self.schema, &path).expect("known property");
                let raw = match inline {
                    Some(value) => {
                        echo.push(format!("--{key}=..."));
                        value
                    }
                    None if primary(schema) == "boolean"
                        && !before
                            .get(index)
                            .is_some_and(|next| BOOLEAN_WORDS.contains(&next.as_str())) =>
                    {
                        echo.push(token.clone());
                        "true".to_string()
                    }
                    None => {
                        let value = before
                            .get(index)
                            .ok_or_else(|| format!("--{key} needs a value"))?;
                        index += 1;
                        echo.extend([token.clone(), "...".to_string()]);
                        value.clone()
                    }
                };
                self.set(&mut parsed, &path, &raw)?;
                continue;
            }
            if let Some((key, value)) = token.split_once('=')
                && let Some(path) = self.path_of(key)
            {
                self.set(&mut parsed, &path, value)?;
                echo.push(format!("{key}=..."));
                continue;
            }
            let Some(name) = positional.get(next_positional) else {
                if let Some((key, value)) = token.split_once('=')
                    && key.len() <= 64
                    && key.starts_with(|first: char| first.is_ascii_alphabetic())
                    && key
                        .chars()
                        .all(|each| each.is_ascii_alphanumeric() || "-._".contains(each))
                {
                    return Err(Mistake {
                        message: format!("unknown argument {key}"),
                        suggestion: self.unknown_key(key, |name| {
                            shown(name, if secret(key) { "..." } else { value })
                        }),
                    });
                }
                return Err(self.extra_positional(tokens, index - 1, &echo, &positional, &parsed));
            };
            next_positional += 1;
            self.set(&mut parsed, &[(*name).to_string()], token)?;
            echo.push(said(token).to_string());
        }
        if let Some(rest) = rest {
            let name = self.spec["rest"]
                .as_str()
                .ok_or("this command takes no arguments after --")?;
            parsed.values.insert(
                name.to_string(),
                Value::Array(rest.iter().cloned().map(Value::String).collect()),
            );
        }
        if !parsed.help
            && let Some(error) = short_list(self.schema, &parsed.values, "")
        {
            return Err(error.into());
        }
        Ok(parsed)
    }

    pub fn missing(&self, parsed: &Parsed) -> Vec<String> {
        self.schema["required"]
            .as_array()
            .map(|names| {
                names
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|name| {
                        if self.bytes_field == Some(*name) {
                            parsed.bytes.is_none()
                        } else {
                            !parsed.values.contains_key(*name)
                        }
                    })
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn spec() -> Value {
        json!({
            "name": "exec",
            "positional": ["id"],
            "rest": "argv",
            "in": {"id": "path", "argv": "body", "env": "body", "timeoutMs": "body", "network": "body", "tty": "body", "label": "query", "content": "bytes", "autoDeleteMinutes": "body"},
            "inputSchema": {
                "type": "object",
                "required": ["id", "argv"],
                "properties": {
                    "id": {"type": "string"},
                    "argv": {"type": "array", "items": {"type": "string"}},
                    "env": {"type": "object", "additionalProperties": {"type": "string"}},
                    "timeoutMs": {"type": "integer"},
                    "tty": {"type": "boolean"},
                    "label": {"type": "array", "minItems": 1, "items": {"type": "string", "pattern": "^[^:]+:"}},
                    "content": {"type": "string"},
                    "autoDeleteMinutes": {"type": ["integer", "null"]},
                    "network": {"type": "object", "properties": {
                        "mode": {"type": "string", "enum": ["open", "allowlist", "blocked"]},
                        "hosts": {"type": "array", "items": {"type": "string"}}
                    }}
                }
            }
        })
    }

    fn parse(tokens: &[&str]) -> Result<Parsed, String> {
        let spec = spec();
        let command = Command::new(&spec);
        command
            .parse(&tokens.iter().map(ToString::to_string).collect::<Vec<_>>())
            .map_err(|mistake| mistake.message)
    }

    #[test]
    fn positional_flags_pairs_and_rest() {
        let parsed = parse(&[
            "sbx-1",
            "--timeout-ms",
            "5000",
            "env=A=1",
            "--env",
            "B=2",
            "--tty",
            "--",
            "python3",
            "-c",
            "print(1)",
        ])
        .unwrap();
        assert_eq!(
            Value::Object(parsed.values),
            json!({"id": "sbx-1", "timeoutMs": 5000, "env": {"A": "1", "B": "2"}, "tty": true, "argv": ["python3", "-c", "print(1)"]})
        );
    }

    #[test]
    fn dotted_keys_lists_enums_and_null() {
        let parsed = parse(&[
            "--network.mode",
            "allowlist",
            "network.hosts=a.com,b.com",
            "--label",
            "x:1",
            "--label=y:2",
            "--auto-delete-minutes",
            "null",
        ])
        .unwrap();
        assert_eq!(
            Value::Object(parsed.values),
            json!({"network": {"mode": "allowlist", "hosts": ["a.com", "b.com"]}, "label": ["x:1", "y:2"], "autoDeleteMinutes": null})
        );
        assert!(parse(&["--network.mode", "sometimes"]).is_err());
        assert!(parse(&["--timeout-ms", "soon"]).is_err());
        assert!(parse(&["--nope", "1"]).is_err());
    }

    #[test]
    fn a_list_with_min_items_cannot_be_left_empty() {
        let parsed = parse(&["network.hosts="]).unwrap();
        assert_eq!(
            Value::Object(parsed.values),
            json!({"network": {"hosts": []}})
        );
        for tokens in [
            &["--label", ""][..],
            &["--label", " , "],
            &["--label", "[]"],
            &["--args", r#"{"label":[]}"#],
        ] {
            let error = parse(tokens).err().unwrap_or_default();
            assert!(error.contains("label"), "{tokens:?}: {error}");
        }
        assert!(parse(&["--label", "x:1"]).is_ok());
        assert!(parse(&["--args", r#"{"label":["x:1"]}"#]).is_ok());
    }

    #[test]
    fn files_literals_args_and_required() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("payload.txt");
        std::fs::write(&file, "from a file").unwrap();
        let parsed = parse(&[
            &format!("content=@{}", file.display()),
            "--args",
            r#"{"id":"sbx-2"}"#,
            "env=K=@@literal",
        ])
        .unwrap();
        assert_eq!(parsed.bytes, Some(Payload::File(file.clone())));
        assert_eq!(parsed.values["id"], "sbx-2");
        assert_eq!(parsed.values["env"], json!({"K": "@literal"}));
        let spec = spec();
        let command = Command::new(&spec);
        assert_eq!(command.missing(&parsed), ["argv"]);
    }

    #[test]
    fn suggestions_take_prefixes_then_the_nearest_spelling() {
        let names = [
            "create",
            "delete",
            "exec",
            "export",
            "list",
            "list-files",
            "start",
        ];
        let guess = |word: &str| closest(word, names);
        assert_eq!(guess("lsit"), Some("list"));
        assert_eq!(guess("lists"), Some("list"));
        assert_eq!(guess("list-file"), Some("list-files"));
        assert_eq!(guess("exe"), Some("exec"));
        assert_eq!(guess("craete"), Some("create"));
        assert_eq!(guess("teleport"), None);
        assert_eq!(guess("sandbox"), None);
        assert_eq!(distance("abc", "acb"), 1);
        let parsed = parse(&["sbx-1", "timeout=5"]).err().unwrap_or_default();
        assert_eq!(parsed, "unknown argument timeout");
        let spec = spec();
        let mistake = Command::new(&spec)
            .parse(&["sbx-1".into(), "--timeout".into(), "5".into()])
            .err()
            .unwrap_or_default();
        assert_eq!(
            mistake.suggestion.as_deref(),
            Some("did you mean `--timeout-ms`?")
        );
    }

    #[test]
    fn a_stray_program_suggests_dash_dash_without_echoing_values() {
        let spec = json!({
            "name": "run",
            "positional": [],
            "rest": "argv",
            "in": {"argv": "body", "secrets": "body", "env": "body"},
            "inputSchema": {"type": "object", "required": ["argv"], "properties": {
                "argv": {"type": "array", "items": {"type": "string"}},
                "env": {"type": "object", "additionalProperties": {"type": "string"}},
                "secrets": {"type": "array", "items": {"type": "object"}}
            }}
        });
        let tokens: Vec<String> = [
            "--secrets",
            r#"[{"value":"s3cret"}]"#,
            "env=A=1",
            "--output=out",
            "echo",
            "it's",
        ]
        .iter()
        .map(ToString::to_string)
        .collect();
        let mistake = Command::new(&spec).parse(&tokens).err().unwrap_or_default();
        assert_eq!(mistake.message, "run takes no positional value, got echo");
        assert_eq!(
            mistake.suggestion.as_deref(),
            Some("did you mean `kumoba run --secrets ... env=... --output=out -- echo ...`?")
        );
        let parsed = parse(&["sbx-1", "--output=x.bin", "--", "ls"]).unwrap();
        assert_eq!(parsed.output.as_deref(), Some("x.bin"));
    }

    #[test]
    fn names_convert_between_cases() {
        assert_eq!(camel("memory-mib"), "memoryMib");
        assert_eq!(kebab("autoStopMinutes"), "auto-stop-minutes");
    }
}
