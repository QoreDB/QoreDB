// SPDX-License-Identifier: Apache-2.0

//! Reads `db.users.find({ age: { $gt: 25 } })` into the JSON command that the
//! MongoDB driver runs. What it does not know is refused: a method or an option
//! left aside would change what a write touches.

use qore_core::error::{EngineError, EngineResult};
use serde_json::{Map, Value as Json, json};

/// The command that `query` stands for. `database` is the one that `db` names.
pub fn to_command(query: &str, database: Option<&str>) -> EngineResult<Json> {
    let trimmed = query.trim();
    let mut command = if trimmed.starts_with('{') {
        serde_json::from_str(trimmed)
            .map_err(|e| EngineError::syntax_error(format!("Invalid JSON: {e}")))?
    } else {
        Parser::new(trimmed).statement()?
    };
    check_keys(&command)?;
    if let (Some(fields), Some(database)) = (command.as_object_mut(), database) {
        fields
            .entry("database")
            .or_insert_with(|| Json::from(database));
    }
    Ok(command)
}

/// The name of an operation, whatever its case and separators.
pub(crate) fn normalize_operation(name: &str) -> String {
    name.chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_lowercase()
}

/// A misspelt `filter` would otherwise reach every document.
fn check_keys(command: &Json) -> EngineResult<()> {
    let Some(fields) = command.as_object() else {
        return Err(EngineError::syntax_error("Expected a JSON object"));
    };
    let operation = match fields.get("operation") {
        None => "find".to_string(),
        Some(Json::String(name)) => normalize_operation(name),
        Some(_) => return Err(EngineError::syntax_error("'operation' must be a text")),
    };
    let known: &[&str] = match operation.as_str() {
        "find" | "findone" => &["query", "filter", "projection", "sort", "skip", "limit"],
        "count" | "countdocuments" | "estimateddocumentcount" => &["query", "filter"],
        "distinct" => &["query", "filter", "field", "key"],
        "aggregate" => &["pipeline"],
        "insert" | "insertone" => &["document"],
        "insertmany" => &["documents"],
        "updateone" | "updatemany" => &["query", "filter", "update", "upsert"],
        "replaceone" => &["query", "filter", "replacement", "upsert"],
        "deleteone" | "deletemany" => &["query", "filter"],
        "findoneandupdate" => &["filter", "update", "options"],
        "findoneandreplace" => &["filter", "replacement", "options"],
        "findoneanddelete" => &["filter", "options"],
        "bulkwrite" => &["operations"],
        "createindex" | "createindexes" => &["keys", "options"],
        "dropindex" | "dropindexes" => &["name"],
        "listindexes" | "createcollection" | "drop" | "dropcollection" | "dropdatabase" => &[],
        // The driver names those that it knows.
        _ => return Ok(()),
    };
    let unknown = fields.keys().find(|key| {
        !["operation", "database", "collection"].contains(&key.as_str())
            && !known.contains(&key.as_str())
    });
    if let Some(key) = unknown {
        return Err(EngineError::syntax_error(format!(
            "Unknown field '{key}' for '{operation}'. Expected: {}",
            known.join(", ")
        )));
    }
    let options: &[&str] = match operation.as_str() {
        "createindex" | "createindexes" => &[
            "name",
            "unique",
            "sparse",
            "expireAfterSeconds",
            "partialFilterExpression",
            // Read by servers before 4.2 only, and still in many scripts.
            "background",
        ],
        _ => &["returnDocument"],
    };
    if let Some(given) = fields.get("options") {
        let Some(given) = given.as_object() else {
            return Err(EngineError::syntax_error("'options' must be an object"));
        };
        if let Some(key) = given.keys().find(|key| !options.contains(&key.as_str())) {
            return Err(unknown_option(&operation, key));
        }
    }
    if fields.contains_key("query") && fields.contains_key("filter") {
        return Err(EngineError::syntax_error(
            "'query' and 'filter' are the same thing: give one of them",
        ));
    }
    Ok(())
}

struct Call {
    name: String,
    arguments: Vec<Json>,
}

impl Call {
    fn refuse<T>(&self, expected: &str) -> EngineResult<T> {
        Err(EngineError::syntax_error(format!(
            "{}() expects {expected}",
            self.name
        )))
    }

    /// Fields named after the arguments, in their order.
    fn fields(self, required: usize, names: &[&str]) -> EngineResult<Map<String, Json>> {
        if self.arguments.len() < required || self.arguments.len() > names.len() {
            return self.refuse(&format!("({})", names.join(", ")));
        }
        Ok(names
            .iter()
            .map(|name| name.to_string())
            .zip(self.arguments)
            .collect())
    }

    /// Same, with an object of options at the end, of which `options` are known.
    fn fields_with_options(
        mut self,
        names: &[&str],
        options: &[&str],
    ) -> EngineResult<Map<String, Json>> {
        let given = match self.arguments.len() == names.len() + 1 {
            true => self.arguments.pop(),
            false => None,
        };
        let name = self.name.clone();
        let mut fields = self.fields(names.len(), names)?;
        match given {
            None => {}
            Some(Json::Object(given)) => {
                for (key, value) in given {
                    if !options.contains(&key.as_str()) {
                        return Err(unknown_option(&name, &key));
                    }
                    fields.insert(key, value);
                }
            }
            Some(_) => {
                return Err(EngineError::syntax_error(format!(
                    "The options of {name}() must be an object"
                )));
            }
        }
        Ok(fields)
    }
}

fn unknown_option(method: &str, option: &str) -> EngineError {
    EngineError::not_supported(format!("Option '{option}' of {method}() is not supported"))
}

fn unknown_method(name: &str) -> EngineError {
    EngineError::not_supported(format!("Method {name}() is not supported"))
}

struct Parser<'a> {
    text: &'a str,
    at: usize,
}

/// Deeper values would exhaust the stack.
const MAX_DEPTH: usize = 100;

impl<'a> Parser<'a> {
    fn new(text: &'a str) -> Self {
        Self { text, at: 0 }
    }

    fn rest(&self) -> &'a str {
        &self.text[self.at..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let next = self.peek()?;
        self.at += next.len_utf8();
        Some(next)
    }

    fn error<T>(&self, message: &str) -> EngineResult<T> {
        let line = self.text[..self.at].matches('\n').count() + 1;
        let near: String = self.rest().chars().take(20).collect();
        Err(EngineError::syntax_error(match near.is_empty() {
            true => format!("{message} at the end of the query"),
            false => format!("{message} on line {line}, near `{near}`"),
        }))
    }

    /// Goes past blanks and comments.
    fn skip(&mut self) -> EngineResult<()> {
        loop {
            let rest = self.rest();
            let trimmed = rest.trim_start();
            self.at += rest.len() - trimmed.len();
            if trimmed.starts_with("//") {
                self.at += trimmed.find('\n').unwrap_or(trimmed.len());
            } else if trimmed.starts_with("/*") {
                let Some(end) = trimmed.find("*/") else {
                    return self.error("Unclosed comment");
                };
                self.at += end + 2;
            } else {
                return Ok(());
            }
        }
    }

    fn take(&mut self, expected: char) -> EngineResult<bool> {
        self.skip()?;
        let found = self.peek() == Some(expected);
        if found {
            self.at += expected.len_utf8();
        }
        Ok(found)
    }

    fn expect(&mut self, expected: char) -> EngineResult<()> {
        match self.take(expected)? {
            true => Ok(()),
            false => self.error(&format!("Expected `{expected}`")),
        }
    }

    fn name(&mut self) -> EngineResult<String> {
        self.skip()?;
        let rest = self.rest();
        let end = rest
            .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
            .unwrap_or(rest.len());
        if end == 0 {
            return self.error("Expected a name");
        }
        self.at += end;
        Ok(rest[..end].to_string())
    }

    fn statement(mut self) -> EngineResult<Json> {
        self.skip()?;
        if self.name()? != "db" {
            self.at = 0;
            return self.error(
                "Expected `db.collection.method(...)` or a JSON command such as \
                 {\"database\": \"db\", \"collection\": \"col\", \"query\": {}}",
            );
        }
        let mut path: Vec<String> = Vec::new();
        let mut database = None;
        let mut calls: Vec<Call> = Vec::new();
        loop {
            if self.take('[')? {
                let Some(Json::String(name)) = self.string()? else {
                    return self.error("Expected a name between quotes");
                };
                self.expect(']')?;
                path.push(name);
                continue;
            }
            if !self.take('.')? {
                break;
            }
            let name = self.name()?;
            if !self.take('(')? {
                if !calls.is_empty() {
                    return self.error("Expected `(`");
                }
                path.push(name);
                continue;
            }
            let call = Call {
                name,
                arguments: self.arguments(')')?,
            };
            match (call.name.as_str(), call.arguments.as_slice()) {
                ("getCollection", [Json::String(name)]) if calls.is_empty() && path.is_empty() => {
                    path.push(name.clone());
                }
                ("getSiblingDB", [Json::String(name)]) if calls.is_empty() && path.is_empty() => {
                    database = Some(name.clone());
                }
                _ => calls.push(call),
            }
        }
        self.take(';')?;
        self.skip()?;
        if self.at < self.text.len() {
            return self.error("Only one command can run at a time: unexpected text");
        }

        let mut calls = calls.into_iter();
        let Some(call) = calls.next() else {
            return Err(EngineError::syntax_error(
                "Call a method of the collection, such as find()",
            ));
        };
        // A dot is part of the name of a collection, such as `fs.files`.
        let mut command = match path.is_empty() {
            true => database_command(call)?,
            false => {
                let mut command = collection_command(call)?;
                command.insert("collection".into(), Json::from(path.join(".")));
                command
            }
        };
        for call in calls {
            chain(&mut command, call)?;
        }
        if let Some(database) = database {
            command.insert("database".into(), Json::from(database));
        }
        Ok(Json::Object(command))
    }

    /// The values up to `close`.
    fn arguments(&mut self, close: char) -> EngineResult<Vec<Json>> {
        self.list(close, 0)
    }

    fn list(&mut self, close: char, depth: usize) -> EngineResult<Vec<Json>> {
        let mut values = Vec::new();
        while !self.take(close)? {
            values.push(self.value(depth + 1)?);
            if !self.take(',')? {
                self.expect(close)?;
                break;
            }
        }
        Ok(values)
    }

    fn value(&mut self, depth: usize) -> EngineResult<Json> {
        if depth > MAX_DEPTH {
            return self.error("Too many nested values");
        }
        self.skip()?;
        if let Some(text) = self.string()? {
            return Ok(text);
        }
        match self.peek() {
            Some('{') => {
                self.bump();
                let mut fields = Map::new();
                while !self.take('}')? {
                    let key = match self.string()? {
                        Some(Json::String(key)) => key,
                        _ => self.name()?,
                    };
                    self.expect(':')?;
                    let value = self.value(depth + 1)?;
                    if fields.insert(key.clone(), value).is_some() {
                        return self.error(&format!("Field '{key}' is given twice"));
                    }
                    if !self.take(',')? {
                        self.expect('}')?;
                        break;
                    }
                }
                Ok(Json::Object(fields))
            }
            Some('[') => {
                self.bump();
                Ok(Json::Array(self.list(']', depth)?))
            }
            Some('/') => self.regex(),
            Some(c) if c.is_ascii_digit() || matches!(c, '-' | '+' | '.') => self.number(),
            _ => self.word(depth),
        }
    }

    /// `None` when no quote is next.
    fn string(&mut self) -> EngineResult<Option<Json>> {
        self.skip()?;
        let Some(quote) = self.peek().filter(|c| matches!(c, '"' | '\'' | '`')) else {
            return Ok(None);
        };
        self.bump();
        let mut text = String::new();
        loop {
            let Some(c) = self.bump() else {
                return self.error("Unclosed text");
            };
            if c == quote {
                return Ok(Some(Json::String(text)));
            }
            if c != '\\' {
                if quote == '`' && c == '$' && self.peek() == Some('{') {
                    return self.error("Expressions are not supported");
                }
                text.push(c);
                continue;
            }
            match self.bump() {
                Some('n') => text.push('\n'),
                Some('t') => text.push('\t'),
                Some('r') => text.push('\r'),
                Some('b') => text.push('\u{8}'),
                Some('f') => text.push('\u{c}'),
                Some('v') => text.push('\u{b}'),
                Some('0') => text.push('\0'),
                Some('\n') => {}
                Some('x') => text.push(self.code_point(2)?),
                Some('u') => text.push(self.code_point(4)?),
                Some(other) => text.push(other),
                None => return self.error("Unclosed text"),
            }
        }
    }

    fn hex(&mut self, digits: usize) -> EngineResult<u32> {
        let code = self
            .rest()
            .get(..digits)
            .filter(|digits| digits.chars().all(|c| c.is_ascii_hexdigit()))
            .and_then(|digits| u32::from_str_radix(digits, 16).ok());
        let Some(code) = code else {
            return self.error("Expected hexadecimal digits");
        };
        self.at += digits;
        Ok(code)
    }

    fn code_point(&mut self, digits: usize) -> EngineResult<char> {
        let mut code = self.hex(digits)?;
        if (0xD800..0xDC00).contains(&code) && self.rest().starts_with("\\u") {
            self.at += 2;
            let low = self.hex(4)?;
            if (0xDC00..0xE000).contains(&low) {
                code = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
            }
        }
        match char::from_u32(code) {
            Some(c) => Ok(c),
            None => self.error("Not a character"),
        }
    }

    fn number(&mut self) -> EngineResult<Json> {
        let rest = self.rest();
        let end = rest
            .char_indices()
            .find(|(at, c)| {
                let after_exponent = rest[..*at].ends_with(['e', 'E']);
                !(c.is_ascii_alphanumeric()
                    || *c == '.'
                    || (matches!(c, '-' | '+') && (*at == 0 || after_exponent)))
            })
            .map_or(rest.len(), |(at, _)| at);
        let written = rest[..end].trim_start_matches('+');
        let number = match written {
            "Infinity" => json!({ "$numberDouble": "Infinity" }),
            "-Infinity" => json!({ "$numberDouble": "-Infinity" }),
            _ => match (written.parse::<i64>(), written.parse::<f64>()) {
                (Ok(whole), _) => Json::from(whole),
                (_, Ok(float)) if float.is_finite() && !written.contains(['n', 'N', 'i', 'I']) => {
                    Json::from(float)
                }
                _ => return self.error("Not a number"),
            },
        };
        self.at += end;
        Ok(number)
    }

    fn regex(&mut self) -> EngineResult<Json> {
        self.bump();
        let mut pattern = String::new();
        let mut in_class = false;
        loop {
            match self.bump() {
                None | Some('\n') => return self.error("Unclosed regular expression"),
                Some('/') if !in_class => break,
                Some('\\') => match self.bump() {
                    Some('/') => pattern.push('/'),
                    Some(c) => pattern.extend(['\\', c]),
                    None => return self.error("Unclosed regular expression"),
                },
                Some(c) => {
                    in_class = (in_class || c == '[') && c != ']';
                    pattern.push(c);
                }
            }
        }
        let rest = self.rest();
        let end = rest
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(rest.len());
        let flags = &rest[..end];
        if flags.contains(|c| !"imsx".contains(c)) {
            return self.error("Only the flags i, m, s and x are supported");
        }
        self.at += end;
        // Options must be in alphabetical order.
        let mut options: Vec<char> = flags.chars().collect();
        options.sort_unstable();
        let options: String = options.into_iter().collect();
        Ok(json!({ "$regularExpression": { "pattern": pattern, "options": options } }))
    }

    /// A constant, or a type of the shell such as `ObjectId("…")`.
    fn word(&mut self, depth: usize) -> EngineResult<Json> {
        let start = self.at;
        let mut name = self.name()?;
        let is_new = name == "new";
        if is_new {
            name = self.name()?;
        }
        if !self.take('(')? {
            return match name.as_str() {
                "true" => Ok(Json::Bool(true)),
                "false" => Ok(Json::Bool(false)),
                "null" => Ok(Json::Null),
                "NaN" | "Infinity" => Ok(json!({ "$numberDouble": name })),
                "MinKey" => Ok(json!({ "$minKey": 1 })),
                "MaxKey" => Ok(json!({ "$maxKey": 1 })),
                _ => {
                    self.at = start;
                    self.error("Unknown value")
                }
            };
        }
        let arguments = self.list(')', depth)?;
        let argument = match arguments.as_slice() {
            [] => None,
            [argument] => Some(argument),
            _ => {
                self.at = start;
                return self.error(&format!("{name}() expects one value"));
            }
        };
        let text = argument.map(|value| match value {
            Json::String(text) => text.clone(),
            other => other.to_string(),
        });
        let value = match (name.as_str(), text) {
            ("ObjectId", Some(id))
                if id.len() == 24 && id.chars().all(|c| c.is_ascii_hexdigit()) =>
            {
                json!({ "$oid": id })
            }
            ("ISODate" | "Date", None) if is_new || name == "ISODate" => {
                json!({ "$date": { "$numberLong": now_ms().to_string() } })
            }
            ("ISODate" | "Date", Some(date)) if is_new || name == "ISODate" => {
                match (argument, date_ms(&date)) {
                    (Some(Json::Number(ms)), _) if ms.is_i64() => {
                        json!({ "$date": { "$numberLong": ms.to_string() } })
                    }
                    (Some(Json::String(_)), Some(ms)) => {
                        json!({ "$date": { "$numberLong": ms.to_string() } })
                    }
                    _ => {
                        self.at = start;
                        return self.error("Not a date");
                    }
                }
            }
            ("NumberLong" | "Long", Some(number)) if number.parse::<i64>().is_ok() => {
                json!({ "$numberLong": number })
            }
            ("NumberInt" | "Int32", Some(number)) if number.parse::<i32>().is_ok() => {
                json!({ "$numberInt": number })
            }
            ("Double", Some(number)) if number.parse::<f64>().is_ok() => {
                json!({ "$numberDouble": number })
            }
            ("NumberDecimal" | "Decimal128", Some(number)) => json!({ "$numberDecimal": number }),
            ("UUID", Some(id)) => json!({ "$uuid": id }),
            ("MinKey", None) => json!({ "$minKey": 1 }),
            ("MaxKey", None) => json!({ "$maxKey": 1 }),
            _ => {
                self.at = start;
                return self.error("Unknown value");
            }
        };
        Ok(value)
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// As the shell does, a date without a time is in UTC.
fn date_ms(text: &str) -> Option<i64> {
    use chrono::{DateTime, NaiveDate, NaiveDateTime};
    if let Ok(date) = DateTime::parse_from_rfc3339(text) {
        return Some(date.timestamp_millis());
    }
    let date = NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f")
        .ok()
        .or_else(|| {
            NaiveDate::parse_from_str(text, "%Y-%m-%d")
                .ok()?
                .and_hms_opt(0, 0, 0)
        })?;
    Some(date.and_utc().timestamp_millis())
}

fn database_command(call: Call) -> EngineResult<Map<String, Json>> {
    let operation = call.name.clone();
    let mut command = match operation.as_str() {
        "createCollection" => call.fields(1, &["collection"])?,
        "dropDatabase" => call.fields(0, &[])?,
        _ => return Err(unknown_method(&operation)),
    };
    command.insert("operation".into(), Json::from(operation));
    Ok(command)
}

fn collection_command(call: Call) -> EngineResult<Map<String, Json>> {
    let mut operation = call.name.clone();
    let write = &["upsert"];
    let mut command = match operation.as_str() {
        "find" | "findOne" => call.fields(0, &["filter", "projection"])?,
        "count" | "countDocuments" => call.fields(0, &["filter"])?,
        "estimatedDocumentCount" => call.fields(0, &[])?,
        "distinct" => call.fields(1, &["field", "filter"])?,
        "aggregate" => call.fields(1, &["pipeline"])?,
        "insertOne" => call.fields(1, &["document"])?,
        "insertMany" => call.fields(1, &["documents"])?,
        "insert" => {
            let is_list = matches!(call.arguments.first(), Some(Json::Array(_)));
            operation = if is_list { "insertMany" } else { "insertOne" }.into();
            call.fields(1, &[if is_list { "documents" } else { "document" }])?
        }
        "updateOne" | "updateMany" => call.fields_with_options(&["filter", "update"], write)?,
        "replaceOne" => call.fields_with_options(&["filter", "replacement"], write)?,
        "deleteOne" | "deleteMany" => call.fields(1, &["filter"])?,
        "findOneAndUpdate" => call.fields(2, &["filter", "update", "options"])?,
        "findOneAndReplace" => call.fields(2, &["filter", "replacement", "options"])?,
        "findOneAndDelete" => call.fields(1, &["filter", "options"])?,
        "bulkWrite" => call.fields(1, &["operations"])?,
        "createIndex" => call.fields(1, &["keys", "options"])?,
        "dropIndex" => call.fields(1, &["name"])?,
        "getIndexes" => {
            operation = "listIndexes".into();
            call.fields(0, &[])?
        }
        "drop" => call.fields(0, &[])?,
        _ => return Err(unknown_method(&operation)),
    };
    command.insert("operation".into(), Json::from(operation));
    Ok(command)
}

/// What follows `find(…)`.
fn chain(command: &mut Map<String, Json>, call: Call) -> EngineResult<()> {
    let is_find = command.get("operation").and_then(Json::as_str) == Some("find");
    match (call.name.as_str(), call.arguments.as_slice()) {
        ("toArray" | "pretty", []) => {}
        ("sort" | "limit" | "skip" | "projection", [argument]) if is_find => {
            command.insert(call.name.clone(), argument.clone());
        }
        ("count", []) if is_find && !["limit", "skip"].iter().any(|k| command.contains_key(*k)) => {
            command.insert("operation".into(), Json::from("countDocuments"));
            command.remove("sort");
            command.remove("projection");
        }
        _ => return Err(unknown_method(&call.name)),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(query: &str) -> Json {
        to_command(query, Some("shop")).unwrap_or_else(|error| panic!("{query}: {error}"))
    }

    #[test]
    fn a_find_keeps_its_filter_and_what_follows() {
        assert_eq!(
            command(
                "db.users.find(\n  // adults\n  { age: { $gt: 25 }, 'a.b': \"it's\", }, { name: 1 }\n)\n\
                 .sort({ name: 1, age: -1 }).skip(5).limit(10).toArray();"
            ),
            json!({
                "filter": { "age": { "$gt": 25 }, "a.b": "it's" }, "projection": { "name": 1 },
                "operation": "find", "collection": "users",
                "sort": { "name": 1, "age": -1 }, "skip": 5, "limit": 10, "database": "shop"
            })
        );
        let sort = command("db.c.find().sort({ z: 1, a: 1 })")["sort"].to_string();
        assert_eq!(sort, r#"{"z":1,"a":1}"#);
    }

    #[test]
    fn collections_and_databases_have_other_names() {
        for (query, collection, database) in [
            ("db.fs.files.find()", "fs.files", "shop"),
            ("db['my-logs'].find()", "my-logs", "shop"),
            ("db.getCollection(\"my logs\").find()", "my logs", "shop"),
            ("db.getSiblingDB('other').logs.find()", "logs", "other"),
        ] {
            let found = command(query);
            assert_eq!(found["collection"], collection, "{query}");
            assert_eq!(found["database"], database, "{query}");
        }
    }

    #[test]
    fn the_types_of_the_shell_are_kept() {
        let values = command(
            r#"db.c.insertOne({
                id: ObjectId("65a1b2c3d4e5f60718293a4b"), at: ISODate("2024-01-02"),
                later: new Date("2024-01-02T03:04:05.006Z"), long: NumberLong("9007199254740993"),
                price: NumberDecimal("1.10"), re: /^a\/[/]b/mi, n: -1.5e3, on: true, off: null,
                text: 'tab\tand \u00e9 \ud83d\ude00', last: Infinity
            })"#,
        );
        assert_eq!(
            values["document"],
            json!({
                "id": { "$oid": "65a1b2c3d4e5f60718293a4b" },
                "at": { "$date": { "$numberLong": "1704153600000" } },
                "later": { "$date": { "$numberLong": "1704164645006" } },
                "long": { "$numberLong": "9007199254740993" },
                "price": { "$numberDecimal": "1.10" },
                "re": { "$regularExpression": { "pattern": "^a/[/]b", "options": "im" } },
                "n": -1500.0, "on": true, "off": null, "text": "tab\tand é 😀",
                "last": { "$numberDouble": "Infinity" }
            })
        );
    }

    #[test]
    fn writes_have_their_options() {
        assert_eq!(
            command("db.c.updateOne({ a: 1 }, { $set: { b: 2 } }, { upsert: true })"),
            json!({
                "filter": { "a": 1 }, "update": { "$set": { "b": 2 } }, "upsert": true,
                "operation": "updateOne", "collection": "c", "database": "shop"
            })
        );
        assert_eq!(command("db.dropDatabase()")["operation"], "dropDatabase");
        assert_eq!(
            command("db.c.find({ a: 1 }).count()")["operation"],
            "countDocuments"
        );
    }

    #[test]
    fn what_is_not_understood_is_refused() {
        for query in [
            "db.c",
            "db.c.find({ a: 1 }",
            "db.c.find({ a: b })",
            "db.c.find({ a: 1, a: 2 })",
            "db.c.find({}).explain()",
            "db.c.find({}).limit(5).count()",
            "db.c.deleteMany()",
            "db.c.deleteMany({}, { collation: {} })",
            "db.c.updateOne({}, {}, { arrayFilters: [] })",
            "db.c.find({}); db.c.drop()",
            "db.c.aggregate([], { allowDiskUse: true })",
            "db.c.find({ id: ObjectId('no') })",
            "db.c.find({ at: ISODate('yesterday') })",
            "db.c.find(function() { return true })",
            "use shop",
            "SELECT 1",
        ] {
            assert!(to_command(query, Some("shop")).is_err(), "{query}");
        }
        let deep = format!("db.c.find({}", "[".repeat(5000));
        assert!(to_command(&deep, None).is_err());
    }

    #[test]
    fn a_misspelt_field_is_refused() {
        for query in [
            r#"{"operation":"deleteMany","database":"d","collection":"c","filtre":{}}"#,
            r#"{"database":"d","collection":"c","where":{}}"#,
            r#"{"database":"d","collection":"c","query":{},"filter":{}}"#,
            r#"{"operation":1,"database":"d","collection":"c"}"#,
        ] {
            assert!(to_command(query, None).is_err(), "{query}");
        }
        let known = r#"{"operation":"find","database":"d","collection":"c","filter":{},"limit":2}"#;
        assert_eq!(to_command(known, Some("shop")).unwrap()["database"], "d");
    }
}
