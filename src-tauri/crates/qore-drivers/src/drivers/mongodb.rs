// SPDX-License-Identifier: Apache-2.0

//! MongoDB Driver
//!
//! Implements the DataEngine trait for MongoDB using the official MongoDB driver.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use futures::future::{AbortHandle, Abortable};
use mongodb::bson::{Bson, Document, doc};
use mongodb::options::{
    ClientOptions, DeleteManyModel, DeleteOneModel, FindOptions, IndexOptions, InsertOneModel,
    ReplaceOneModel, ReturnDocument, Tls, TlsOptions, UpdateManyModel, UpdateOneModel, WriteModel,
};
use mongodb::{Client, ClientSession, IndexModel};
use qore_core::cursor::{Cursor, KeysetPlan};
use qore_core::types::RowData as QRowData;
use tokio::sync::{Mutex, RwLock};

use crate::mongo_pipeline::{assert_no_forbidden_operators, validate_pipeline};
use crate::mongo_shell::{normalize_operation, to_command};

/// Hard ceiling on the number of documents the non-streaming `execute` path
/// will accumulate in memory from a single MongoDB query.
const MAX_NON_STREAMING_ROWS: usize = 1_000_000;

fn too_many_rows_error() -> EngineError {
    EngineError::result_too_large(MAX_NON_STREAMING_ROWS as u64, MAX_NON_STREAMING_ROWS as u64)
}
use qore_core::error::{EngineError, EngineResult};
use qore_core::traits::DataEngine;
use qore_core::traits::{StreamEvent, StreamSender};
use qore_core::types::{
    CancelSupport, Collection, CollectionList, CollectionListOptions, CollectionType, ColumnInfo,
    ConnectionConfig, FilterOperator, MaintenanceMessage, MaintenanceMessageLevel,
    MaintenanceOperationInfo, MaintenanceOperationType, MaintenanceRequest, MaintenanceResult,
    Namespace, PaginatedQueryResult, PaginationCapability, QueryId, QueryResult, Row as QRow,
    SearchMode, SessionId, SnapshotSupport, SortDirection, TableColumn, TableIndex,
    TableQueryOptions, TableSchema, TruncateAllResult, Value, host_for_url,
};

pub struct MongoSession {
    pub client: Client,
    pub transaction_session: Mutex<Option<ClientSession>>,
    pub supports_transactions: bool,
}

impl MongoSession {
    pub fn new(client: Client, supports_transactions: bool) -> Self {
        Self {
            client,
            transaction_session: Mutex::new(None),
            supports_transactions,
        }
    }
}

/// What the document editor sends for a field it takes out of the document.
const REMOVED_FIELD: &str = "$qoreRemoved";

pub struct MongoDriver {
    sessions: Arc<RwLock<HashMap<SessionId, Arc<MongoSession>>>>,
    active_queries: Arc<Mutex<HashMap<QueryId, (SessionId, AbortHandle)>>>,
}

impl MongoDriver {
    pub fn new() -> Self {
        Self {
            sessions: Arc::new(RwLock::new(HashMap::new())),
            active_queries: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Default timeout for server selection and connection (10 seconds)
    const DEFAULT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

    async fn create_client_and_ping(
        config: &ConnectionConfig,
        classify_auth_error: bool,
    ) -> EngineResult<Client> {
        let conn_str = Self::build_connection_string(config);

        let mut options = ClientOptions::parse(&conn_str)
            .await
            .map_err(|e| EngineError::connection_failed(e.to_string()))?;

        // Bound connection attempts so an unreachable host fails fast instead of hanging.
        options.connect_timeout = Some(Self::DEFAULT_TIMEOUT);
        options.server_selection_timeout = Some(Self::DEFAULT_TIMEOUT);

        Self::apply_custom_ca(&mut options, config)?;

        let client = Client::with_options(options)
            .map_err(|e| EngineError::connection_failed(e.to_string()))?;

        client
            .database("admin")
            .run_command(doc! { "ping": 1 })
            .await
            .map_err(|e| {
                let msg = e.to_string();
                if classify_auth_error && msg.contains("Authentication failed") {
                    EngineError::auth_failed(msg)
                } else {
                    EngineError::connection_failed(msg)
                }
            })?;

        Ok(client)
    }

    /// Points TLS verification at a PEM bundle instead of the system trust
    /// store. Amazon DocumentDB is signed by an Amazon CA that most machines do
    /// not trust, so without this the connection fails verification rather than
    /// falling back to an unverified one.
    fn apply_custom_ca(options: &mut ClientOptions, config: &ConnectionConfig) -> EngineResult<()> {
        let Some(path) = config
            .ssl_ca_cert
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
        else {
            return Ok(());
        };

        if !std::path::Path::new(path).is_file() {
            return Err(EngineError::connection_failed(format!(
                "Cannot read CA certificate '{path}'"
            )));
        }

        // Keep whatever the URI already negotiated — `tlsAllowInvalidHostnames`
        // in particular, which a tunnelled DocumentDB needs. Replacing the
        // whole `Tls` value would silently drop it.
        let mut tls = match options.tls.take() {
            Some(Tls::Enabled(existing)) => existing,
            _ => TlsOptions::builder().build(),
        };
        tls.ca_file_path = Some(std::path::PathBuf::from(path));
        options.tls = Some(Tls::Enabled(tls));
        Ok(())
    }

    async fn get_session(&self, session: SessionId) -> EngineResult<Arc<MongoSession>> {
        let sessions = self.sessions.read().await;
        sessions
            .get(&session)
            .cloned()
            .ok_or_else(|| EngineError::session_not_found(session.0.to_string()))
    }

    fn build_connection_string(config: &ConnectionConfig) -> String {
        use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};

        let db = config.database.as_deref().unwrap_or("admin");

        // Username/password must be percent-encoded so `@`, `:`, `/` don't break the URI parser.
        let credentials = if !config.username.is_empty() {
            let encoded_user = utf8_percent_encode(&config.username, NON_ALPHANUMERIC);
            let encoded_pass = utf8_percent_encode(&config.password, NON_ALPHANUMERIC);
            format!("{}:{}@", encoded_user, encoded_pass)
        } else {
            String::new()
        };

        // `mongodb+srv` resolves hosts and port via DNS: the URI carries no port.
        let srv = config
            .options
            .get("srv")
            .is_some_and(|v| v.eq_ignore_ascii_case("true"));
        let (scheme, authority) = if srv {
            ("mongodb+srv", host_for_url(&config.host).into_owned())
        } else {
            (
                "mongodb",
                format!("{}:{}", host_for_url(&config.host), config.port),
            )
        };

        let mut params: Vec<(String, String)> = Vec::new();
        if !config.username.is_empty() {
            let auth_source = config
                .options
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("authsource"))
                .map(|(_, v)| v.clone())
                .unwrap_or_else(|| "admin".to_string());
            params.push(("authSource".to_string(), auth_source));
        }
        // SRV negotiates TLS on its own; `tls=false` would break every Atlas cluster.
        if !srv {
            params.push((
                "tls".to_string(),
                if config.ssl { "true" } else { "false" }.to_string(),
            ));
        }
        for (key, value) in &config.options {
            if key == "srv" || key.eq_ignore_ascii_case("authsource") {
                continue;
            }
            if !srv && (key.eq_ignore_ascii_case("tls") || key.eq_ignore_ascii_case("ssl")) {
                continue;
            }
            params.push((key.clone(), value.clone()));
        }

        let query = params
            .iter()
            .map(|(k, v)| format!("{}={}", k, utf8_percent_encode(v, NON_ALPHANUMERIC)))
            .collect::<Vec<_>>()
            .join("&");

        format!("{}://{}{}/{}?{}", scheme, credentials, authority, db, query)
    }

    /// Converts BSON to JSON.
    fn document_to_row(doc: &Document) -> QRow {
        let json = serde_json::to_value(doc).unwrap_or(serde_json::Value::Null);
        QRow {
            values: vec![Value::Json(json)],
        }
    }

    /// Column info for document-centric output.
    fn document_column_info() -> Vec<ColumnInfo> {
        vec![ColumnInfo {
            name: "document".into(),
            data_type: "json".into(),
            nullable: true,
            masked: false,
        }]
    }

    /// Whole numbers are 32 bits wide when they fit, as the shell sends them.
    fn json_to_document(value: &serde_json::Value) -> Result<Document, String> {
        let fields = value.as_object().ok_or("expected an object")?;
        Document::try_from(fields.clone()).map_err(|e| e.to_string())
    }

    /// The database, the collection and the filter of a command.
    fn read_target(command: &serde_json::Value) -> EngineResult<(String, String, Document)> {
        let name = |field: &str| {
            command[field]
                .as_str()
                .map(str::to_string)
                .ok_or_else(|| EngineError::syntax_error(format!("Missing '{field}' field")))
        };
        let filter = match command.get("query").or_else(|| command.get("filter")) {
            None => doc! {},
            Some(filter) => {
                // Reject `$where`/`$accumulator`/`$function` here too; otherwise the `find` path
                // would bypass the aggregation ban (audit B4-C4).
                assert_no_forbidden_operators(filter).map_err(|e| {
                    EngineError::validation(format!(
                        "forbidden operator in query: {}",
                        e.user_message()
                    ))
                })?;
                Self::json_to_document(filter)
                    .map_err(|e| EngineError::syntax_error(format!("Invalid query: {e}")))?
            }
        };
        Ok((name("database")?, name("collection")?, filter))
    }

    fn find_options(command: &serde_json::Value) -> EngineResult<FindOptions> {
        let document = |field: &str| match command.get(field) {
            None | Some(serde_json::Value::Null) => Ok(None),
            Some(value) => {
                assert_no_forbidden_operators(value)
                    .map_err(|e| EngineError::validation(e.user_message()))?;
                Self::json_to_document(value)
                    .map(Some)
                    .map_err(|e| EngineError::syntax_error(format!("Invalid '{field}': {e}")))
            }
        };
        let count = |field: &str| match command.get(field) {
            None | Some(serde_json::Value::Null) => Ok(None),
            Some(value) => value
                .as_u64()
                .filter(|count| i64::try_from(*count).is_ok())
                .map(Some)
                .ok_or_else(|| {
                    EngineError::syntax_error(format!("'{field}' must be a positive whole number"))
                }),
        };
        let mut options = FindOptions::default();
        options.projection = document("projection")?;
        options.sort = document("sort")?;
        options.skip = count("skip")?;
        options.limit = match Self::operation(command).as_str() {
            "findone" => Some(1),
            _ => count("limit")?.map(|limit| limit as i64),
        };
        Ok(options)
    }

    fn operation(command: &serde_json::Value) -> String {
        command["operation"]
            .as_str()
            .map_or_else(|| "find".to_string(), normalize_operation)
    }

    fn is_upsert(command: &serde_json::Value) -> EngineResult<bool> {
        match command.get("upsert") {
            None => Ok(false),
            Some(value) => value
                .as_bool()
                .ok_or_else(|| EngineError::syntax_error("'upsert' must be true or false")),
        }
    }

    fn value_to_bson(value: &Value) -> mongodb::bson::Bson {
        use mongodb::bson::Bson;
        match value {
            Value::Null => Bson::Null,
            Value::Bool(b) => Bson::Boolean(*b),
            Value::Int(i) => Bson::Int64(*i),
            Value::Float(f) => Bson::Double(*f),
            Value::Text(s) => {
                if let Ok(oid) = mongodb::bson::oid::ObjectId::parse_str(s) {
                    Bson::ObjectId(oid)
                } else {
                    Bson::String(s.clone())
                }
            }
            Value::Bytes(b) => Bson::Binary(mongodb::bson::Binary {
                subtype: mongodb::bson::spec::BinarySubtype::Generic,
                bytes: b.clone(),
            }),
            Value::Json(j) => Bson::try_from(j.clone())
                .or_else(|_| mongodb::bson::to_bson(j))
                .unwrap_or(Bson::Null),
            Value::Array(arr) => Bson::Array(arr.iter().map(Self::value_to_bson).collect()),
        }
    }

    /// An identifier that is a string of 24 digits looks like an `ObjectId`.
    fn key_filter(primary_key: &QRowData) -> Document {
        let mut filter = Document::new();
        for (key, value) in &primary_key.columns {
            let bson = Self::value_to_bson(value);
            if let (mongodb::bson::Bson::ObjectId(id), Value::Text(text)) = (&bson, value) {
                filter.insert(key, doc! { "$in": [id, text] });
            } else {
                filter.insert(key, bson);
            }
        }
        filter
    }

    fn row_data_to_document(data: &QRowData) -> Document {
        let mut doc = Document::new();
        for (key, value) in &data.columns {
            if key == "_id" {
                if let Value::Null = value {
                    continue;
                }
                if let Value::Text(s) = value {
                    if s.is_empty() {
                        continue;
                    }
                }
            }
            let is_identifier = key == "_id";
            doc.insert(
                key,
                match is_identifier {
                    true => Self::value_to_bson(value),
                    false => Self::written_bson(value),
                },
            );
        }
        doc
    }

    /// An `ObjectId` is shown as `{"$oid": …}`: a text is a text, whatever its digits.
    fn written_bson(value: &Value) -> mongodb::bson::Bson {
        use mongodb::bson::Bson;
        match value {
            Value::Text(text) => Bson::String(text.clone()),
            Value::Array(items) => Bson::Array(items.iter().map(Self::written_bson).collect()),
            other => Self::value_to_bson(other),
        }
    }

    /// Gives `new` the types of `old`, which JSON does not tell: the width of a
    /// whole number, or that `5` was `5.0`.
    fn keep_types(new: &mut mongodb::bson::Bson, old: &mongodb::bson::Bson) {
        use mongodb::bson::Bson;
        let kept = match (&mut *new, old) {
            (Bson::Document(new), Bson::Document(old)) => {
                for (key, value) in new.iter_mut() {
                    if let Some(old) = old.get(key) {
                        Self::keep_types(value, old);
                    }
                }
                return;
            }
            (Bson::Array(new), Bson::Array(old)) => {
                for (index, value) in new.iter_mut().enumerate() {
                    if let Some(old) = old.get(index).or(old.last()) {
                        Self::keep_types(value, old);
                    }
                }
                return;
            }
            (Bson::Int32(n), Bson::Int64(_)) => Bson::Int64(i64::from(*n)),
            (Bson::Int64(n), Bson::Int32(_)) => match i32::try_from(*n) {
                Ok(n) => Bson::Int32(n),
                Err(_) => return,
            },
            (Bson::Int32(n), Bson::Double(_)) => Bson::Double(f64::from(*n)),
            (Bson::Int64(n), Bson::Double(_)) if n.unsigned_abs() <= 1 << 53 => {
                Bson::Double(*n as f64)
            }
            (Bson::String(text), Bson::ObjectId(_)) => {
                match mongodb::bson::oid::ObjectId::parse_str(text) {
                    Ok(id) => Bson::ObjectId(id),
                    Err(_) => return,
                }
            }
            _ => return,
        };
        *new = kept;
    }

    /// Boundary cursor from the `_id` of `doc`.
    ///
    /// Only for a walk along `_id`, which every document has and which is never
    /// an array. A sort on another field follows the smallest or the largest
    /// item of an array, where a filter matches any of them: that walk would
    /// show documents again.
    fn cursor_from_document(plan: &KeysetPlan, doc: &Document) -> Option<String> {
        if !matches!(plan.keys(), [key] if key.column == "_id") {
            return None;
        }
        let value = match doc.get("_id")? {
            mongodb::bson::Bson::Document(_) => return None,
            mongodb::bson::Bson::Double(number) if !number.is_finite() => return None,
            value => Self::bson_to_value(value),
        };
        Cursor::new(plan.keys().to_vec(), vec![value]).encode().ok()
    }

    /// BSON to the normalized `Value`, going through JSON so ObjectId, dates
    /// and the other extended types keep a representation the cursor can carry
    /// and compare on the way back.
    fn bson_to_value(value: &mongodb::bson::Bson) -> Value {
        match value {
            mongodb::bson::Bson::String(text) => Value::Text(text.clone()),
            mongodb::bson::Bson::Int32(number) => Value::Int(*number as i64),
            mongodb::bson::Bson::Int64(number) => Value::Int(*number),
            mongodb::bson::Bson::Double(number) => Value::Float(*number),
            mongodb::bson::Bson::Boolean(flag) => Value::Bool(*flag),
            mongodb::bson::Bson::Null => Value::Null,
            other => serde_json::to_value(other)
                .map(Value::Json)
                .unwrap_or(Value::Null),
        }
    }

    /// Applied to the filter rather than to `skip`, so the cost stops growing
    /// with depth and concurrent writes stop shifting rows between pages.
    ///
    /// `$gt` and `$lt` only compare values of the same type, where the sort
    /// orders the types too: those that follow are asked for by name.
    fn keyset_filter(plan: &KeysetPlan, values: &[Value]) -> EngineResult<Document> {
        let ([key], [value]) = (plan.keys(), values) else {
            return Err(EngineError::validation("Cursor is not one of MongoDB"));
        };
        let value = match value {
            // Not `value_to_bson`, which takes 24 hexadecimal digits for an ObjectId.
            Value::Text(text) => mongodb::bson::Bson::String(text.clone()),
            Value::Json(json) => mongodb::bson::Bson::try_from(json.clone())
                .map_err(|e| EngineError::validation(format!("Cursor value is malformed: {e}")))?,
            value => Self::value_to_bson(value),
        };
        let branches: Vec<Document> = Self::values_after(&value, key.descending)
            .into_iter()
            .map(|condition| doc! { &key.column: condition })
            .collect();
        Ok(match branches.is_empty() {
            true => doc! { "$nor": [{}] },
            false => doc! { "$or": branches },
        })
    }

    /// Conditions on a field, any of which places it after `value`.
    fn values_after(value: &mongodb::bson::Bson, descending: bool) -> Vec<mongodb::bson::Bson> {
        use mongodb::bson::Bson;
        /// By type, in the order of the server.
        const TYPES: [&[&str]; 13] = [
            &["minKey"],
            &["null"],
            &["number"],
            &["string", "symbol"],
            &["object"],
            &["array"],
            &["binData"],
            &["objectId"],
            &["bool"],
            &["date"],
            &["timestamp"],
            &["regex"],
            &["maxKey"],
        ];
        let rank = match value {
            Bson::MinKey => 0,
            Bson::Null | Bson::Undefined => 1,
            Bson::Int32(_) | Bson::Int64(_) | Bson::Double(_) | Bson::Decimal128(_) => 2,
            Bson::String(_) | Bson::Symbol(_) => 3,
            Bson::Document(_) => 4,
            Bson::Array(_) => 5,
            Bson::Binary(_) => 6,
            Bson::ObjectId(_) => 7,
            Bson::Boolean(_) => 8,
            Bson::DateTime(_) => 9,
            Bson::Timestamp(_) => 10,
            Bson::RegularExpression(_) => 11,
            _ => 12,
        };
        let mut conditions = Vec::new();
        if rank != 1 {
            let operator = if descending { "$lt" } else { "$gt" };
            conditions.push(Bson::Document(doc! { operator: value.clone() }));
        }
        let others = if descending {
            &TYPES[..rank]
        } else {
            &TYPES[rank + 1..]
        };
        if !others.is_empty() {
            let names: Vec<&str> = others.iter().copied().flatten().copied().collect();
            conditions.push(Bson::Document(doc! { "$type": names }));
        }
        conditions
    }

    /// Builds the `$or` regex conditions for a search term over `fields`.
    /// Anchored mode emits `^term`, which lets an index on the field be used;
    /// the default substring form cannot.
    fn regex_conditions<'a>(
        options: &TableQueryOptions,
        term: &str,
        fields: impl Iterator<Item = &'a str>,
    ) -> Vec<Document> {
        let escaped = Self::escape_regex(term);
        let anchored = options.effective_search_mode() == SearchMode::StartsWith;
        let pattern = if anchored {
            format!("^{escaped}")
        } else {
            escaped
        };
        fields
            .map(|field| doc! { field: { "$regex": pattern.as_str(), "$options": "i" } })
            .collect()
    }

    fn escape_regex(term: &str) -> String {
        let special_chars = [
            '.', '^', '$', '*', '+', '?', '(', ')', '[', ']', '{', '}', '|', '\\',
        ];
        let mut escaped = String::with_capacity(term.len() * 2);
        for c in term.chars() {
            if special_chars.contains(&c) {
                escaped.push('\\');
            }
            escaped.push(c);
        }
        escaped
    }

    /// Restricts a user-supplied field name to a safe identifier charset before
    /// it is interpolated into an aggregation expression (`$field`) or used as a
    /// BSON key. Prevents operator/path injection (e.g. `$where`, `a.$op`).
    /// Dotted paths for nested fields are allowed; everything else is rejected.
    fn is_valid_field_name(name: &str) -> bool {
        !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
    }

    fn hello_supports_transactions(hello: &Document) -> bool {
        let has_set_name = matches!(hello.get("setName"), Some(Bson::String(_)));
        let is_mongos = matches!(hello.get("msg"), Some(Bson::String(msg)) if msg == "isdbgrid");
        let has_sessions = !matches!(
            hello.get("logicalSessionTimeoutMinutes"),
            Some(Bson::Null) | None
        );

        (has_set_name || is_mongos) && has_sessions
    }

    async fn detect_transaction_support(client: &Client) -> bool {
        let admin = client.database("admin");
        let hello = match admin.run_command(doc! { "hello": 1 }).await {
            Ok(doc) => doc,
            Err(_) => match admin.run_command(doc! { "isMaster": 1 }).await {
                Ok(doc) => doc,
                Err(err) => {
                    tracing::warn!("MongoDB: Failed to detect transaction support: {}", err);
                    return false;
                }
            },
        };

        Self::hello_supports_transactions(&hello)
    }
}

impl Default for MongoDriver {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl DataEngine for MongoDriver {
    fn driver_id(&self) -> &'static str {
        "mongodb"
    }

    fn driver_name(&self) -> &'static str {
        "MongoDB"
    }

    async fn test_connection(&self, config: &ConnectionConfig) -> EngineResult<()> {
        let _ = Self::create_client_and_ping(config, true).await?;
        Ok(())
    }

    async fn connect(&self, config: &ConnectionConfig) -> EngineResult<SessionId> {
        let client = Self::create_client_and_ping(config, false).await?;

        let session_id = SessionId::new();
        let supports_transactions = Self::detect_transaction_support(&client).await;
        let mongo_session = Arc::new(MongoSession::new(client, supports_transactions));

        let mut sessions = self.sessions.write().await;
        sessions.insert(session_id, mongo_session);

        Ok(session_id)
    }

    async fn disconnect(&self, session: SessionId) -> EngineResult<()> {
        let mut sessions = self.sessions.write().await;

        let mongo_session = sessions
            .remove(&session)
            .ok_or_else(|| EngineError::session_not_found(session.0.to_string()))?;
        drop(sessions);

        let mut tx_guard = mongo_session.transaction_session.lock().await;
        if let Some(mut txn) = tx_guard.take() {
            if let Err(err) = txn.abort_transaction().await {
                tracing::warn!(
                    "MongoDB: Failed to abort transaction on disconnect: {}",
                    err
                );
            }
        }

        Ok(())
    }

    async fn ping(&self, session: SessionId) -> EngineResult<()> {
        let mongo_session = self.get_session(session).await?;
        mongo_session
            .client
            .database("admin")
            .run_command(doc! { "ping": 1 })
            .await
            .map_err(|e| EngineError::connection_failed(format!("Ping failed: {e}")))?;
        Ok(())
    }

    async fn list_namespaces(&self, session: SessionId) -> EngineResult<Vec<Namespace>> {
        let mongo_session = self.get_session(session).await?;

        let databases = mongo_session
            .client
            .list_database_names()
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let namespaces = databases
            .into_iter()
            .filter(|db| db != "admin" && db != "config" && db != "local")
            .map(Namespace::new)
            .collect();

        Ok(namespaces)
    }

    async fn create_database(
        &self,
        session: SessionId,
        name: &str,
        options: Option<Value>,
    ) -> EngineResult<()> {
        let mongo_session = self.get_session(session).await?;
        let client = &mongo_session.client;

        // MongoDB only materialises a database when its first collection is created — require one.
        let collection_name = if let Some(opts) = options {
            match opts {
                Value::Json(json) => json
                    .get("collection")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                _ => None,
            }
        } else {
            None
        };

        let collection_name = collection_name.ok_or_else(|| {
            EngineError::validation("Collection name is required to create a MongoDB database")
        })?;

        let mut tx_guard = mongo_session.transaction_session.lock().await;
        if let Some(txn) = tx_guard.as_mut() {
            client
                .database(name)
                .run_command(doc! { "create": collection_name })
                .session(&mut *txn)
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?;
        } else {
            drop(tx_guard);
            client
                .database(name)
                .run_command(doc! { "create": collection_name })
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?;
        }

        Ok(())
    }

    async fn drop_database(&self, session: SessionId, name: &str) -> EngineResult<()> {
        let mongo_session = self.get_session(session).await?;
        let client = &mongo_session.client;

        let mut tx_guard = mongo_session.transaction_session.lock().await;
        if let Some(txn) = tx_guard.as_mut() {
            client
                .database(name)
                .run_command(doc! { "dropDatabase": 1 })
                .session(&mut *txn)
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?;
        } else {
            drop(tx_guard);
            client
                .database(name)
                .drop()
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?;
        }

        tracing::info!("MongoDB: Successfully dropped database '{}'", name);
        Ok(())
    }

    async fn list_collections(
        &self,
        session: SessionId,
        namespace: &Namespace,
        options: CollectionListOptions,
    ) -> EngineResult<CollectionList> {
        let mongo_session = self.get_session(session).await?;

        let db = mongo_session.client.database(&namespace.database);
        let collection_names = db
            .list_collection_names()
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        // MongoDB has no server-side pattern search for `listCollections`; filter and paginate in memory.
        let mut filtered: Vec<String> = if let Some(search) = &options.search {
            let search = search.to_lowercase();
            collection_names
                .into_iter()
                .filter(|name| name.to_lowercase().contains(&search))
                .collect()
        } else {
            collection_names
        };

        filtered.sort();

        let total_count = filtered.len();

        let paginated = if let Some(limit) = options.page_size {
            let page = options.page.unwrap_or(1).max(1);
            let offset = ((page - 1) * limit) as usize;
            let limit = limit as usize;

            if offset >= filtered.len() {
                Vec::new()
            } else {
                filtered.into_iter().skip(offset).take(limit).collect()
            }
        } else {
            filtered
        };

        let collections = paginated
            .into_iter()
            .map(|name| Collection {
                namespace: namespace.clone(),
                name,
                collection_type: CollectionType::Collection,
            })
            .collect();

        Ok(CollectionList {
            collections,
            total_count: total_count as u32,
        })
    }

    async fn execute_in_namespace(
        &self,
        session: SessionId,
        namespace: Option<Namespace>,
        query: &str,
        query_id: QueryId,
    ) -> EngineResult<QueryResult> {
        let database = namespace
            .as_ref()
            .map(|namespace| namespace.database.as_str());
        let command = to_command(query, database)?.to_string();
        self.execute(session, &command, query_id).await
    }

    async fn execute_stream_in_namespace(
        &self,
        session: SessionId,
        namespace: Option<Namespace>,
        query: &str,
        query_id: QueryId,
        sender: StreamSender,
    ) -> EngineResult<()> {
        let database = namespace
            .as_ref()
            .map(|namespace| namespace.database.as_str());
        let command = to_command(query, database)?.to_string();
        self.execute_stream(session, &command, query_id, sender)
            .await
    }

    async fn execute_stream(
        &self,
        session: SessionId,
        query: &str,
        query_id: QueryId,
        sender: StreamSender,
    ) -> EngineResult<()> {
        let parsed = to_command(query, None)?;
        if !matches!(Self::operation(&parsed).as_str(), "find" | "findone") {
            let result = self.execute(session, query, query_id).await?;
            if !result.columns.is_empty() {
                let _ = sender.send(StreamEvent::Columns(result.columns)).await;
            }
            let count = result.affected_rows.unwrap_or(result.rows.len() as u64);
            if !result.rows.is_empty() {
                let _ = sender.send(StreamEvent::RowBatch(result.rows)).await;
            }
            let _ = sender.send(StreamEvent::Done(count)).await;
            return Ok(());
        }
        let mongo_session = self.get_session(session).await?;
        let client = mongo_session.client.clone();
        let mongo_session = Arc::clone(&mongo_session);

        let (abort_handle, abort_reg) = AbortHandle::new_pair();
        {
            let mut active = self.active_queries.lock().await;
            active.insert(query_id, (session, abort_handle));
        }

        let sender_inner = sender.clone();
        let result = Abortable::new(
            async move {
                let sender = sender_inner;
                let (database, collection_name, filter) = Self::read_target(&parsed)?;
                let options = Self::find_options(&parsed)?;

                let collection = client
                    .database(&database)
                    .collection::<Document>(&collection_name);
                let mut tx_guard = mongo_session.transaction_session.lock().await;
                if let Some(txn) = tx_guard.as_mut() {
                    let mut cursor = collection
                        .find(filter)
                        .with_options(options)
                        .session(&mut *txn)
                        .await
                        .map_err(|e| EngineError::execution_error(e.to_string()))?;

                    let columns = Self::document_column_info();
                    if sender.send(StreamEvent::Columns(columns)).await.is_err() {
                        return Ok(());
                    }

                    let mut row_count = 0;
                    let mut batch = Vec::with_capacity(500);
                    while let Some(doc_result) = cursor.next(&mut *txn).await {
                        let doc =
                            doc_result.map_err(|e| EngineError::execution_error(e.to_string()))?;
                        let row = Self::document_to_row(&doc);
                        batch.push(row);
                        row_count += 1;
                        if batch.len() >= 500 {
                            if sender
                                .send(StreamEvent::RowBatch(std::mem::replace(
                                    &mut batch,
                                    Vec::with_capacity(500),
                                )))
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                    if !batch.is_empty() {
                        let _ = sender.send(StreamEvent::RowBatch(batch)).await;
                    }

                    let _ = sender.send(StreamEvent::Done(row_count)).await;
                    return Ok(());
                }

                drop(tx_guard);
                let mut cursor = collection
                    .find(filter)
                    .with_options(options)
                    .await
                    .map_err(|e| EngineError::execution_error(e.to_string()))?;

                // Send columns info first
                let columns = Self::document_column_info();
                if sender.send(StreamEvent::Columns(columns)).await.is_err() {
                    return Ok(());
                }

                let mut row_count = 0;
                let mut batch = Vec::with_capacity(500);
                use futures::TryStreamExt;

                while let Some(doc) = cursor
                    .try_next()
                    .await
                    .map_err(|e| EngineError::execution_error(e.to_string()))?
                {
                    let row = Self::document_to_row(&doc);
                    batch.push(row);
                    row_count += 1;
                    if batch.len() >= 500 {
                        if sender
                            .send(StreamEvent::RowBatch(std::mem::replace(
                                &mut batch,
                                Vec::with_capacity(500),
                            )))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                }
                if !batch.is_empty() {
                    let _ = sender.send(StreamEvent::RowBatch(batch)).await;
                }

                let _ = sender.send(StreamEvent::Done(row_count)).await;
                Ok(())
            },
            abort_reg,
        )
        .await;

        {
            let mut active = self.active_queries.lock().await;
            active.remove(&query_id);
        }

        match result {
            Ok(inner) => inner,
            Err(_) => {
                let _ = sender
                    .send(StreamEvent::Error("Query cancelled".to_string()))
                    .await;
                Err(EngineError::Cancelled)
            }
        }
    }

    async fn execute(
        &self,
        session: SessionId,
        query: &str,
        query_id: QueryId,
    ) -> EngineResult<QueryResult> {
        let parsed = to_command(query, None)?;
        let mongo_session = self.get_session(session).await?;
        let client = mongo_session.client.clone();
        let mongo_session = Arc::clone(&mongo_session);

        let (abort_handle, abort_reg) = AbortHandle::new_pair();
        {
            let mut active = self.active_queries.lock().await;
            active.insert(query_id, (session, abort_handle));
        }

        let result = Abortable::new(
            async move {
                let start = Instant::now();
                {
                    if let Some(operation) = parsed.get("operation").and_then(|v| v.as_str()) {
                        let op = normalize_operation(operation);
                        match op.as_str() {
                            "createcollection" => {
                                let database = parsed["database"]
                                    .as_str()
                                    .ok_or_else(|| EngineError::syntax_error("Missing 'database' field"))?;
                                let coll_name = parsed["collection"]
                                    .as_str()
                                    .ok_or_else(|| EngineError::syntax_error("Missing 'collection' field"))?;

                                let mut tx_guard = mongo_session.transaction_session.lock().await;
                                if let Some(txn) = tx_guard.as_mut() {
                                    client
                                        .database(database)
                                        .run_command(doc! { "create": coll_name })
                                        .session(&mut *txn)
                                        .await
                                        .map_err(|e| EngineError::execution_error(e.to_string()))?;
                                } else {
                                    drop(tx_guard);
                                    client
                                        .database(database)
                                        .run_command(doc! { "create": coll_name })
                                        .await
                                        .map_err(|e| EngineError::execution_error(e.to_string()))?;
                                }

                                let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;
                                return Ok(QueryResult {
                                    columns: Vec::new(),
                                    rows: Vec::new(),
                                    affected_rows: None,
                                    execution_time_ms,
                                });
                            }
                            "insertone" | "insert" => {
                                let database = parsed["database"]
                                    .as_str()
                                    .ok_or_else(|| EngineError::syntax_error("Missing 'database' field"))?;
                                let coll_name = parsed["collection"]
                                    .as_str()
                                    .ok_or_else(|| EngineError::syntax_error("Missing 'collection' field"))?;
                                let document = parsed.get("document")
                                    .ok_or_else(|| EngineError::syntax_error("Missing 'document' field"))?;
                                let bson_doc = Self::json_to_document(document)
                                    .map_err(|e| EngineError::syntax_error(format!("Invalid document: {}", e)))?;

                                let col = client.database(database).collection::<Document>(coll_name);
                                let mut tx_guard = mongo_session.transaction_session.lock().await;
                                if let Some(txn) = tx_guard.as_mut() {
                                    col.insert_one(bson_doc)
                                        .session(&mut *txn)
                                        .await
                                        .map_err(|e| EngineError::execution_error(e.to_string()))?;
                                } else {
                                    drop(tx_guard);
                                    col.insert_one(bson_doc)
                                        .await
                                        .map_err(|e| EngineError::execution_error(e.to_string()))?;
                                }

                                let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;
                                return Ok(QueryResult {
                                    columns: Vec::new(),
                                    rows: Vec::new(),
                                    affected_rows: Some(1),
                                    execution_time_ms,
                                });
                            }
                            "insertmany" => {
                                let database = parsed["database"]
                                    .as_str()
                                    .ok_or_else(|| EngineError::syntax_error("Missing 'database' field"))?;
                                let coll_name = parsed["collection"]
                                    .as_str()
                                    .ok_or_else(|| EngineError::syntax_error("Missing 'collection' field"))?;
                                let documents = parsed.get("documents")
                                    .and_then(|v| v.as_array())
                                    .ok_or_else(|| EngineError::syntax_error("Missing or invalid 'documents' array"))?;

                                let bson_docs: Vec<Document> = documents
                                    .iter()
                                    .map(|d| Self::json_to_document(d)
                                        .map_err(|e| EngineError::syntax_error(format!("Invalid document: {}", e))))
                                    .collect::<EngineResult<Vec<_>>>()?;
                                let count = bson_docs.len() as u64;

                                let col = client.database(database).collection::<Document>(coll_name);
                                let mut tx_guard = mongo_session.transaction_session.lock().await;
                                if let Some(txn) = tx_guard.as_mut() {
                                    col.insert_many(bson_docs)
                                        .session(&mut *txn)
                                        .await
                                        .map_err(|e| EngineError::execution_error(e.to_string()))?;
                                } else {
                                    drop(tx_guard);
                                    col.insert_many(bson_docs)
                                        .await
                                        .map_err(|e| EngineError::execution_error(e.to_string()))?;
                                }

                                let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;
                                return Ok(QueryResult {
                                    columns: Vec::new(),
                                    rows: Vec::new(),
                                    affected_rows: Some(count),
                                    execution_time_ms,
                                });
                            }
                            "updateone" => {
                                let database = parsed["database"]
                                    .as_str()
                                    .ok_or_else(|| EngineError::syntax_error("Missing 'database' field"))?;
                                let coll_name = parsed["collection"]
                                    .as_str()
                                    .ok_or_else(|| EngineError::syntax_error("Missing 'collection' field"))?;
                                let filter = parsed.get("filter")
                                    .or_else(|| parsed.get("query"))
                                    .ok_or_else(|| EngineError::syntax_error("Missing 'filter' field"))?;
                                let update = parsed.get("update")
                                    .ok_or_else(|| EngineError::syntax_error("Missing 'update' field"))?;
                                let filter_doc = Self::json_to_document(filter)
                                    .map_err(|e| EngineError::syntax_error(format!("Invalid filter: {}", e)))?;
                                let update_doc = Self::json_to_document(update)
                                    .map_err(|e| EngineError::syntax_error(format!("Invalid update: {}", e)))?;
                                let is_upsert = Self::is_upsert(&parsed)?;

                                let col = client.database(database).collection::<Document>(coll_name);
                                let mut tx_guard = mongo_session.transaction_session.lock().await;
                                let result = if let Some(txn) = tx_guard.as_mut() {
                                    col.update_one(filter_doc, update_doc)
                                        .upsert(is_upsert)
                                        .session(&mut *txn)
                                        .await
                                        .map_err(|e| EngineError::execution_error(e.to_string()))?
                                } else {
                                    drop(tx_guard);
                                    col.update_one(filter_doc, update_doc)
                                        .upsert(is_upsert)
                                        .await
                                        .map_err(|e| EngineError::execution_error(e.to_string()))?
                                };

                                let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;
                                return Ok(QueryResult {
                                    columns: Vec::new(),
                                    rows: Vec::new(),
                                    affected_rows: Some(
                                        result.modified_count + u64::from(result.upserted_id.is_some()),
                                    ),
                                    execution_time_ms,
                                });
                            }
                            "updatemany" => {
                                let database = parsed["database"]
                                    .as_str()
                                    .ok_or_else(|| EngineError::syntax_error("Missing 'database' field"))?;
                                let coll_name = parsed["collection"]
                                    .as_str()
                                    .ok_or_else(|| EngineError::syntax_error("Missing 'collection' field"))?;
                                let filter = parsed.get("filter")
                                    .or_else(|| parsed.get("query"))
                                    .ok_or_else(|| EngineError::syntax_error("Missing 'filter' field"))?;
                                let update = parsed.get("update")
                                    .ok_or_else(|| EngineError::syntax_error("Missing 'update' field"))?;
                                let filter_doc = Self::json_to_document(filter)
                                    .map_err(|e| EngineError::syntax_error(format!("Invalid filter: {}", e)))?;
                                let update_doc = Self::json_to_document(update)
                                    .map_err(|e| EngineError::syntax_error(format!("Invalid update: {}", e)))?;
                                let is_upsert = Self::is_upsert(&parsed)?;

                                let col = client.database(database).collection::<Document>(coll_name);
                                let mut tx_guard = mongo_session.transaction_session.lock().await;
                                let result = if let Some(txn) = tx_guard.as_mut() {
                                    col.update_many(filter_doc, update_doc)
                                        .upsert(is_upsert)
                                        .session(&mut *txn)
                                        .await
                                        .map_err(|e| EngineError::execution_error(e.to_string()))?
                                } else {
                                    drop(tx_guard);
                                    col.update_many(filter_doc, update_doc)
                                        .upsert(is_upsert)
                                        .await
                                        .map_err(|e| EngineError::execution_error(e.to_string()))?
                                };

                                let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;
                                return Ok(QueryResult {
                                    columns: Vec::new(),
                                    rows: Vec::new(),
                                    affected_rows: Some(
                                        result.modified_count + u64::from(result.upserted_id.is_some()),
                                    ),
                                    execution_time_ms,
                                });
                            }
                            "replaceone" => {
                                let (database, coll_name, filter) = Self::read_target(&parsed)?;
                                if parsed.get("query").or_else(|| parsed.get("filter")).is_none() {
                                    return Err(EngineError::syntax_error("Missing 'filter' field"));
                                }
                                let replacement = parsed.get("replacement").ok_or_else(|| {
                                    EngineError::syntax_error("Missing 'replacement' field")
                                })?;
                                let replacement =
                                    Self::json_to_document(replacement).map_err(|e| {
                                        EngineError::syntax_error(format!(
                                            "Invalid replacement: {e}"
                                        ))
                                    })?;
                                let col = client
                                    .database(&database)
                                    .collection::<Document>(&coll_name);
                                let replace = col
                                    .replace_one(filter, replacement)
                                    .upsert(Self::is_upsert(&parsed)?);
                                let mut tx_guard = mongo_session.transaction_session.lock().await;
                                let result = match tx_guard.as_mut() {
                                    Some(txn) => replace.session(&mut *txn).await,
                                    None => {
                                        drop(tx_guard);
                                        replace.await
                                    }
                                }
                                .map_err(|e| EngineError::execution_error(e.to_string()))?;
                                return Ok(QueryResult::with_affected_rows(
                                    result.modified_count + u64::from(result.upserted_id.is_some()),
                                    start.elapsed().as_micros() as f64 / 1000.0,
                                ));
                            }
                            "deleteone" => {
                                let database = parsed["database"]
                                    .as_str()
                                    .ok_or_else(|| EngineError::syntax_error("Missing 'database' field"))?;
                                let coll_name = parsed["collection"]
                                    .as_str()
                                    .ok_or_else(|| EngineError::syntax_error("Missing 'collection' field"))?;
                                let filter = parsed.get("filter")
                                    .or_else(|| parsed.get("query"))
                                    .ok_or_else(|| EngineError::syntax_error("Missing 'filter' field"))?;
                                let filter_doc = Self::json_to_document(filter)
                                    .map_err(|e| EngineError::syntax_error(format!("Invalid filter: {}", e)))?;

                                let col = client.database(database).collection::<Document>(coll_name);
                                let mut tx_guard = mongo_session.transaction_session.lock().await;
                                let result = if let Some(txn) = tx_guard.as_mut() {
                                    col.delete_one(filter_doc)
                                        .session(&mut *txn)
                                        .await
                                        .map_err(|e| EngineError::execution_error(e.to_string()))?
                                } else {
                                    drop(tx_guard);
                                    col.delete_one(filter_doc)
                                        .await
                                        .map_err(|e| EngineError::execution_error(e.to_string()))?
                                };

                                let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;
                                return Ok(QueryResult {
                                    columns: Vec::new(),
                                    rows: Vec::new(),
                                    affected_rows: Some(result.deleted_count),
                                    execution_time_ms,
                                });
                            }
                            "deletemany" => {
                                let database = parsed["database"]
                                    .as_str()
                                    .ok_or_else(|| EngineError::syntax_error("Missing 'database' field"))?;
                                let coll_name = parsed["collection"]
                                    .as_str()
                                    .ok_or_else(|| EngineError::syntax_error("Missing 'collection' field"))?;
                                let empty_obj = serde_json::Value::Object(serde_json::Map::new());
                                let filter = parsed.get("filter")
                                    .or_else(|| parsed.get("query"))
                                    .unwrap_or(&empty_obj);
                                let filter_doc = Self::json_to_document(filter)
                                    .map_err(|e| EngineError::syntax_error(format!("Invalid filter: {}", e)))?;

                                let col = client.database(database).collection::<Document>(coll_name);
                                let mut tx_guard = mongo_session.transaction_session.lock().await;
                                let result = if let Some(txn) = tx_guard.as_mut() {
                                    col.delete_many(filter_doc)
                                        .session(&mut *txn)
                                        .await
                                        .map_err(|e| EngineError::execution_error(e.to_string()))?
                                } else {
                                    drop(tx_guard);
                                    col.delete_many(filter_doc)
                                        .await
                                        .map_err(|e| EngineError::execution_error(e.to_string()))?
                                };

                                let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;
                                return Ok(QueryResult {
                                    columns: Vec::new(),
                                    rows: Vec::new(),
                                    affected_rows: Some(result.deleted_count),
                                    execution_time_ms,
                                });
                            }
                            "dropcollection" | "drop" => {
                                let database = parsed["database"]
                                    .as_str()
                                    .ok_or_else(|| EngineError::syntax_error("Missing 'database' field"))?;
                                let coll_name = parsed["collection"]
                                    .as_str()
                                    .ok_or_else(|| EngineError::syntax_error("Missing 'collection' field"))?;

                                let mut tx_guard = mongo_session.transaction_session.lock().await;
                                if let Some(txn) = tx_guard.as_mut() {
                                    client
                                        .database(database)
                                        .collection::<Document>(coll_name)
                                        .drop()
                                        .session(&mut *txn)
                                        .await
                                        .map_err(|e| EngineError::execution_error(e.to_string()))?;
                                } else {
                                    drop(tx_guard);
                                    client
                                        .database(database)
                                        .collection::<Document>(coll_name)
                                        .drop()
                                        .await
                                        .map_err(|e| EngineError::execution_error(e.to_string()))?;
                                }

                                let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;
                                return Ok(QueryResult {
                                    columns: Vec::new(),
                                    rows: Vec::new(),
                                    affected_rows: None,
                                    execution_time_ms,
                                });
                            }
                            "dropdatabase" => {
                                let database = parsed["database"]
                                    .as_str()
                                    .ok_or_else(|| EngineError::syntax_error("Missing 'database' field"))?;

                                let mut tx_guard = mongo_session.transaction_session.lock().await;
                                if let Some(txn) = tx_guard.as_mut() {
                                    client
                                        .database(database)
                                        .drop()
                                        .session(&mut *txn)
                                        .await
                                        .map_err(|e| EngineError::execution_error(e.to_string()))?;
                                } else {
                                    drop(tx_guard);
                                    client
                                        .database(database)
                                        .drop()
                                        .await
                                        .map_err(|e| EngineError::execution_error(e.to_string()))?;
                                }

                                let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;
                                return Ok(QueryResult {
                                    columns: Vec::new(),
                                    rows: Vec::new(),
                                    affected_rows: None,
                                    execution_time_ms,
                                });
                            }
                            "createindex" | "createindexes" => {
                                let database = parsed["database"]
                                    .as_str()
                                    .ok_or_else(|| EngineError::syntax_error("Missing 'database' field"))?;
                                let coll_name = parsed["collection"]
                                    .as_str()
                                    .ok_or_else(|| EngineError::syntax_error("Missing 'collection' field"))?;
                                let keys_json = parsed.get("keys")
                                    .ok_or_else(|| EngineError::syntax_error("Missing 'keys' field"))?;
                                let keys_doc = Self::json_to_document(keys_json)
                                    .map_err(|e| EngineError::syntax_error(format!("Invalid 'keys': {}", e)))?;
                                if keys_doc.is_empty() {
                                    return Err(EngineError::syntax_error(
                                        "'keys' must contain at least one field",
                                    ));
                                }

                                let mut options = IndexOptions::default();
                                if let Some(opts) = parsed.get("options").and_then(|v| v.as_object()) {
                                    if let Some(name) = opts.get("name").and_then(|v| v.as_str()) {
                                        options.name = Some(name.to_string());
                                    }
                                    if let Some(unique) = opts.get("unique").and_then(|v| v.as_bool()) {
                                        options.unique = Some(unique);
                                    }
                                    if let Some(sparse) = opts.get("sparse").and_then(|v| v.as_bool()) {
                                        options.sparse = Some(sparse);
                                    }
                                    if let Some(ttl) = opts
                                        .get("expireAfterSeconds")
                                        .and_then(|v| v.as_u64())
                                    {
                                        options.expire_after =
                                            Some(std::time::Duration::from_secs(ttl));
                                    }
                                    if let Some(pfe) = opts.get("partialFilterExpression") {
                                        let doc = Self::json_to_document(pfe).map_err(|e| {
                                            EngineError::syntax_error(format!(
                                                "Invalid 'partialFilterExpression': {}",
                                                e
                                            ))
                                        })?;
                                        options.partial_filter_expression = Some(doc);
                                    }
                                }
                                let model = IndexModel::builder()
                                    .keys(keys_doc)
                                    .options(options)
                                    .build();

                                let col = client
                                    .database(database)
                                    .collection::<Document>(coll_name);
                                let mut tx_guard = mongo_session.transaction_session.lock().await;
                                let created = if let Some(txn) = tx_guard.as_mut() {
                                    col.create_index(model)
                                        .session(&mut *txn)
                                        .await
                                        .map_err(|e| EngineError::execution_error(e.to_string()))?
                                } else {
                                    drop(tx_guard);
                                    col.create_index(model)
                                        .await
                                        .map_err(|e| EngineError::execution_error(e.to_string()))?
                                };

                                let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;
                                let columns = vec![ColumnInfo {
                                    name: "index_name".into(),
                                    data_type: "string".into(),
                                    nullable: false,
                                    masked: false,
                                }];
                                let rows = vec![QRow {
                                    values: vec![Value::Text(created.index_name)],
                                }];
                                return Ok(QueryResult {
                                    columns,
                                    rows,
                                    affected_rows: Some(1),
                                    execution_time_ms,
                                });
                            }
                            "dropindex" | "dropindexes" => {
                                let database = parsed["database"]
                                    .as_str()
                                    .ok_or_else(|| EngineError::syntax_error("Missing 'database' field"))?;
                                let coll_name = parsed["collection"]
                                    .as_str()
                                    .ok_or_else(|| EngineError::syntax_error("Missing 'collection' field"))?;
                                let name = parsed.get("name").and_then(|v| v.as_str()).ok_or_else(
                                    || EngineError::syntax_error("Missing 'name' field (index name)"),
                                )?;
                                if name == "_id_" || name == "*" {
                                    return Err(EngineError::syntax_error(format!(
                                        "Dropping '{}' is not allowed",
                                        name
                                    )));
                                }

                                let db = client.database(database);
                                let mut tx_guard = mongo_session.transaction_session.lock().await;
                                if let Some(txn) = tx_guard.as_mut() {
                                    db.run_command(
                                        doc! { "dropIndexes": coll_name, "index": name },
                                    )
                                    .session(&mut *txn)
                                    .await
                                    .map_err(|e| EngineError::execution_error(e.to_string()))?;
                                } else {
                                    drop(tx_guard);
                                    db.run_command(
                                        doc! { "dropIndexes": coll_name, "index": name },
                                    )
                                    .await
                                    .map_err(|e| EngineError::execution_error(e.to_string()))?;
                                }

                                let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;
                                return Ok(QueryResult {
                                    columns: Vec::new(),
                                    rows: Vec::new(),
                                    affected_rows: Some(1),
                                    execution_time_ms,
                                });
                            }
                            "bulkwrite" => {
                                let database = parsed["database"].as_str().ok_or_else(|| {
                                    EngineError::syntax_error("Missing 'database' field")
                                })?;
                                let coll_name = parsed["collection"].as_str().ok_or_else(|| {
                                    EngineError::syntax_error("Missing 'collection' field")
                                })?;
                                let operations = parsed
                                    .get("operations")
                                    .and_then(|v| v.as_array())
                                    .ok_or_else(|| {
                                        EngineError::syntax_error(
                                            "Missing or invalid 'operations' array",
                                        )
                                    })?;
                                if operations.is_empty() {
                                    return Err(EngineError::syntax_error(
                                        "'operations' must contain at least one write",
                                    ));
                                }

                                let ns = mongodb::Namespace {
                                    db: database.to_string(),
                                    coll: coll_name.to_string(),
                                };
                                let mut models: Vec<WriteModel> = Vec::with_capacity(operations.len());
                                for (idx, op) in operations.iter().enumerate() {
                                    let obj = op.as_object().ok_or_else(|| {
                                        EngineError::syntax_error(format!(
                                            "Operation {} is not an object",
                                            idx
                                        ))
                                    })?;
                                    if obj.len() != 1 {
                                        return Err(EngineError::syntax_error(format!(
                                            "Operation {} must have exactly one key (insertOne/updateOne/updateMany/replaceOne/deleteOne/deleteMany)",
                                            idx
                                        )));
                                    }
                                    let (kind_raw, body) = obj.iter().next().unwrap();
                                    let kind = kind_raw.to_ascii_lowercase();
                                    let body_obj = body.as_object().ok_or_else(|| {
                                        EngineError::syntax_error(format!(
                                            "Operation {} body must be an object",
                                            idx
                                        ))
                                    })?;
                                    let model = match kind.as_str() {
                                        "insertone" => {
                                            let doc = body_obj.get("document").ok_or_else(|| {
                                                EngineError::syntax_error(format!(
                                                    "Op {}: missing 'document'",
                                                    idx
                                                ))
                                            })?;
                                            let doc_bson = Self::json_to_document(doc)
                                                .map_err(|e| {
                                                    EngineError::syntax_error(format!(
                                                        "Op {}: invalid document: {}",
                                                        idx, e
                                                    ))
                                                })?;
                                            WriteModel::InsertOne(
                                                InsertOneModel::builder()
                                                    .namespace(ns.clone())
                                                    .document(doc_bson)
                                                    .build(),
                                            )
                                        }
                                        "updateone" | "updatemany" => {
                                            let filter = body_obj.get("filter").ok_or_else(|| {
                                                EngineError::syntax_error(format!(
                                                    "Op {}: missing 'filter'",
                                                    idx
                                                ))
                                            })?;
                                            let update = body_obj.get("update").ok_or_else(|| {
                                                EngineError::syntax_error(format!(
                                                    "Op {}: missing 'update'",
                                                    idx
                                                ))
                                            })?;
                                            let filter_doc = Self::json_to_document(filter)
                                                .map_err(|e| {
                                                    EngineError::syntax_error(format!(
                                                        "Op {}: invalid filter: {}",
                                                        idx, e
                                                    ))
                                                })?;
                                            let update_doc = Self::json_to_document(update)
                                                .map_err(|e| {
                                                    EngineError::syntax_error(format!(
                                                        "Op {}: invalid update: {}",
                                                        idx, e
                                                    ))
                                                })?;
                                            let upsert = body_obj
                                                .get("upsert")
                                                .and_then(|v| v.as_bool());
                                            if kind == "updateone" {
                                                let mut m = UpdateOneModel::builder()
                                                    .namespace(ns.clone())
                                                    .filter(filter_doc)
                                                    .update(update_doc)
                                                    .build();
                                                m.upsert = upsert;
                                                WriteModel::UpdateOne(m)
                                            } else {
                                                let mut m = UpdateManyModel::builder()
                                                    .namespace(ns.clone())
                                                    .filter(filter_doc)
                                                    .update(update_doc)
                                                    .build();
                                                m.upsert = upsert;
                                                WriteModel::UpdateMany(m)
                                            }
                                        }
                                        "replaceone" => {
                                            let filter = body_obj.get("filter").ok_or_else(|| {
                                                EngineError::syntax_error(format!(
                                                    "Op {}: missing 'filter'",
                                                    idx
                                                ))
                                            })?;
                                            let replacement =
                                                body_obj.get("replacement").ok_or_else(|| {
                                                    EngineError::syntax_error(format!(
                                                        "Op {}: missing 'replacement'",
                                                        idx
                                                    ))
                                                })?;
                                            let filter_doc = Self::json_to_document(filter)
                                                .map_err(|e| {
                                                    EngineError::syntax_error(format!(
                                                        "Op {}: invalid filter: {}",
                                                        idx, e
                                                    ))
                                                })?;
                                            let replace_doc = Self::json_to_document(replacement)
                                                .map_err(|e| {
                                                    EngineError::syntax_error(format!(
                                                        "Op {}: invalid replacement: {}",
                                                        idx, e
                                                    ))
                                                })?;
                                            let upsert = body_obj
                                                .get("upsert")
                                                .and_then(|v| v.as_bool());
                                            let mut m = ReplaceOneModel::builder()
                                                .namespace(ns.clone())
                                                .filter(filter_doc)
                                                .replacement(replace_doc)
                                                .build();
                                            m.upsert = upsert;
                                            WriteModel::ReplaceOne(m)
                                        }
                                        "deleteone" => {
                                            let filter = body_obj.get("filter").ok_or_else(|| {
                                                EngineError::syntax_error(format!(
                                                    "Op {}: missing 'filter'",
                                                    idx
                                                ))
                                            })?;
                                            let filter_doc = Self::json_to_document(filter)
                                                .map_err(|e| {
                                                    EngineError::syntax_error(format!(
                                                        "Op {}: invalid filter: {}",
                                                        idx, e
                                                    ))
                                                })?;
                                            WriteModel::DeleteOne(
                                                DeleteOneModel::builder()
                                                    .namespace(ns.clone())
                                                    .filter(filter_doc)
                                                    .build(),
                                            )
                                        }
                                        "deletemany" => {
                                            let filter = body_obj.get("filter").ok_or_else(|| {
                                                EngineError::syntax_error(format!(
                                                    "Op {}: missing 'filter'",
                                                    idx
                                                ))
                                            })?;
                                            let filter_doc = Self::json_to_document(filter)
                                                .map_err(|e| {
                                                    EngineError::syntax_error(format!(
                                                        "Op {}: invalid filter: {}",
                                                        idx, e
                                                    ))
                                                })?;
                                            WriteModel::DeleteMany(
                                                DeleteManyModel::builder()
                                                    .namespace(ns.clone())
                                                    .filter(filter_doc)
                                                    .build(),
                                            )
                                        }
                                        other => {
                                            return Err(EngineError::syntax_error(format!(
                                                "Op {}: unknown kind '{}'",
                                                idx, other
                                            )));
                                        }
                                    };
                                    models.push(model);
                                }

                                let mut tx_guard =
                                    mongo_session.transaction_session.lock().await;
                                let result = if let Some(txn) = tx_guard.as_mut() {
                                    client
                                        .bulk_write(models)
                                        .session(&mut *txn)
                                        .await
                                        .map_err(|e| {
                                            EngineError::execution_error(e.to_string())
                                        })?
                                } else {
                                    drop(tx_guard);
                                    client.bulk_write(models).await.map_err(|e| {
                                        EngineError::execution_error(e.to_string())
                                    })?
                                };

                                let execution_time_ms =
                                    start.elapsed().as_micros() as f64 / 1000.0;
                                let columns = vec![
                                    ColumnInfo {
                                        name: "inserted_count".into(),
                                        data_type: "int".into(),
                                        nullable: false,
                                        masked: false,
                                    },
                                    ColumnInfo {
                                        name: "matched_count".into(),
                                        data_type: "int".into(),
                                        nullable: false,
                                        masked: false,
                                    },
                                    ColumnInfo {
                                        name: "modified_count".into(),
                                        data_type: "int".into(),
                                        nullable: false,
                                        masked: false,
                                    },
                                    ColumnInfo {
                                        name: "deleted_count".into(),
                                        data_type: "int".into(),
                                        nullable: false,
                                        masked: false,
                                    },
                                    ColumnInfo {
                                        name: "upserted_count".into(),
                                        data_type: "int".into(),
                                        nullable: false,
                                        masked: false,
                                    },
                                ];
                                let rows = vec![QRow {
                                    values: vec![
                                        Value::Int(result.inserted_count),
                                        Value::Int(result.matched_count),
                                        Value::Int(result.modified_count),
                                        Value::Int(result.deleted_count),
                                        Value::Int(result.upserted_count),
                                    ],
                                }];
                                let affected = result
                                    .inserted_count
                                    .saturating_add(result.modified_count)
                                    .saturating_add(result.deleted_count)
                                    .saturating_add(result.upserted_count);
                                return Ok(QueryResult {
                                    columns,
                                    rows,
                                    affected_rows: Some(affected.max(0) as u64),
                                    execution_time_ms,
                                });
                            }
                            "findoneandupdate"
                            | "findoneandreplace"
                            | "findoneanddelete" => {
                                let database = parsed["database"].as_str().ok_or_else(|| {
                                    EngineError::syntax_error("Missing 'database' field")
                                })?;
                                let coll_name = parsed["collection"].as_str().ok_or_else(|| {
                                    EngineError::syntax_error("Missing 'collection' field")
                                })?;
                                let filter = parsed.get("filter").ok_or_else(|| {
                                    EngineError::syntax_error("Missing 'filter' field")
                                })?;
                                let filter_doc = Self::json_to_document(filter).map_err(
                                    |e| {
                                        EngineError::syntax_error(format!(
                                            "Invalid 'filter': {}",
                                            e
                                        ))
                                    },
                                )?;
                                let return_doc_after = parsed
                                    .get("options")
                                    .and_then(|o| o.get("returnDocument"))
                                    .and_then(|v| v.as_str())
                                    .map(|s| s.eq_ignore_ascii_case("after"))
                                    .unwrap_or(false);

                                let col = client
                                    .database(database)
                                    .collection::<Document>(coll_name);
                                let mut tx_guard =
                                    mongo_session.transaction_session.lock().await;

                                let result: Option<Document> = match op.as_str() {
                                    "findoneanddelete" => {
                                        if let Some(txn) = tx_guard.as_mut() {
                                            col.find_one_and_delete(filter_doc)
                                                .session(&mut *txn)
                                                .await
                                                .map_err(|e| {
                                                    EngineError::execution_error(e.to_string())
                                                })?
                                        } else {
                                            drop(tx_guard);
                                            col.find_one_and_delete(filter_doc)
                                                .await
                                                .map_err(|e| {
                                                    EngineError::execution_error(e.to_string())
                                                })?
                                        }
                                    }
                                    "findoneandupdate" => {
                                        let update = parsed.get("update").ok_or_else(|| {
                                            EngineError::syntax_error("Missing 'update' field")
                                        })?;
                                        let update_doc = Self::json_to_document(update)
                                            .map_err(|e| {
                                                EngineError::syntax_error(format!(
                                                    "Invalid 'update': {}",
                                                    e
                                                ))
                                            })?;
                                        let rd = if return_doc_after {
                                            ReturnDocument::After
                                        } else {
                                            ReturnDocument::Before
                                        };
                                        if let Some(txn) = tx_guard.as_mut() {
                                            col.find_one_and_update(filter_doc, update_doc)
                                                .return_document(rd)
                                                .session(&mut *txn)
                                                .await
                                                .map_err(|e| {
                                                    EngineError::execution_error(e.to_string())
                                                })?
                                        } else {
                                            drop(tx_guard);
                                            col.find_one_and_update(filter_doc, update_doc)
                                                .return_document(rd)
                                                .await
                                                .map_err(|e| {
                                                    EngineError::execution_error(e.to_string())
                                                })?
                                        }
                                    }
                                    "findoneandreplace" => {
                                        let replacement = parsed.get("replacement").ok_or_else(
                                            || {
                                                EngineError::syntax_error(
                                                    "Missing 'replacement' field",
                                                )
                                            },
                                        )?;
                                        let replace_doc = Self::json_to_document(replacement)
                                            .map_err(|e| {
                                                EngineError::syntax_error(format!(
                                                    "Invalid 'replacement': {}",
                                                    e
                                                ))
                                            })?;
                                        let rd = if return_doc_after {
                                            ReturnDocument::After
                                        } else {
                                            ReturnDocument::Before
                                        };
                                        if let Some(txn) = tx_guard.as_mut() {
                                            col.find_one_and_replace(filter_doc, replace_doc)
                                                .return_document(rd)
                                                .session(&mut *txn)
                                                .await
                                                .map_err(|e| {
                                                    EngineError::execution_error(e.to_string())
                                                })?
                                        } else {
                                            drop(tx_guard);
                                            col.find_one_and_replace(filter_doc, replace_doc)
                                                .return_document(rd)
                                                .await
                                                .map_err(|e| {
                                                    EngineError::execution_error(e.to_string())
                                                })?
                                        }
                                    }
                                    _ => unreachable!("outer match constrains op to the three findOneAnd* variants"),
                                };

                                let execution_time_ms =
                                    start.elapsed().as_micros() as f64 / 1000.0;
                                let documents: Vec<Document> =
                                    result.into_iter().collect();
                                let columns = Self::document_column_info();
                                let rows: Vec<QRow> =
                                    documents.iter().map(Self::document_to_row).collect();
                                return Ok(QueryResult {
                                    columns,
                                    rows,
                                    affected_rows: Some(if documents.is_empty() {
                                        0
                                    } else {
                                        1
                                    }),
                                    execution_time_ms,
                                });
                            }
                            "aggregate" => {
                                let database = parsed["database"]
                                    .as_str()
                                    .ok_or_else(|| EngineError::syntax_error("Missing 'database' field"))?;
                                let coll_name = parsed["collection"]
                                    .as_str()
                                    .ok_or_else(|| EngineError::syntax_error("Missing 'collection' field"))?;

                                let validated = validate_pipeline(&parsed).map_err(|e| {
                                    EngineError::syntax_error(format!(
                                        "Invalid aggregation pipeline: {}",
                                        e.user_message()
                                    ))
                                })?;

                                let mut stage_docs: Vec<Document> =
                                    Vec::with_capacity(validated.stages.len());
                                for (idx, stage) in validated.stages.iter().enumerate() {
                                    let mut stage_obj = serde_json::Map::new();
                                    stage_obj.insert(stage.operator.clone(), stage.body.clone());
                                    let stage_json = serde_json::Value::Object(stage_obj);
                                    let doc = Self::json_to_document(&stage_json).map_err(|e| {
                                        EngineError::syntax_error(format!(
                                            "Stage {} ({}) is not a valid BSON document: {}",
                                            idx, stage.operator, e
                                        ))
                                    })?;
                                    stage_docs.push(doc);
                                }

                                let col = client
                                    .database(database)
                                    .collection::<Document>(coll_name);

                                let mut tx_guard = mongo_session.transaction_session.lock().await;
                                let documents: Vec<Document> = if let Some(txn) = tx_guard.as_mut() {
                                    let mut cursor = col
                                        .aggregate(stage_docs)
                                        .session(&mut *txn)
                                        .await
                                        .map_err(|e| EngineError::execution_error(e.to_string()))?;

                                    let mut out: Vec<Document> = Vec::new();
                                    while let Some(doc_result) = cursor.next(&mut *txn).await {
                                        let doc = doc_result
                                            .map_err(|e| EngineError::execution_error(e.to_string()))?;
                                        if out.len() >= MAX_NON_STREAMING_ROWS {
                                            return Err(too_many_rows_error());
                                        }
                                        out.push(doc);
                                    }
                                    out
                                } else {
                                    drop(tx_guard);
                                    let mut cursor = col
                                        .aggregate(stage_docs)
                                        .await
                                        .map_err(|e| EngineError::execution_error(e.to_string()))?;

                                    let mut out: Vec<Document> = Vec::new();
                                    use futures::TryStreamExt;
                                    while let Some(doc) = cursor
                                        .try_next()
                                        .await
                                        .map_err(|e| EngineError::execution_error(e.to_string()))?
                                    {
                                        if out.len() >= MAX_NON_STREAMING_ROWS {
                                            return Err(too_many_rows_error());
                                        }
                                        out.push(doc);
                                    }
                                    out
                                };

                                let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;
                                let columns = Self::document_column_info();
                                let rows: Vec<QRow> = documents
                                    .iter()
                                    .map(Self::document_to_row)
                                    .collect();

                                return Ok(QueryResult {
                                    columns,
                                    rows,
                                    affected_rows: None,
                                    execution_time_ms,
                                });
                            }
                            // Read ops fall through to the generic `find` execution path below.
                            "find" | "findone" => {}
                            "count" | "countdocuments" | "estimateddocumentcount" => {
                                let (database, collection_name, filter) =
                                    Self::read_target(&parsed)?;
                                let col = client
                                    .database(&database)
                                    .collection::<Document>(&collection_name);

                                let mut tx_guard =
                                    mongo_session.transaction_session.lock().await;
                                let count = if let Some(txn) = tx_guard.as_mut() {
                                    col.count_documents(filter)
                                        .session(&mut *txn)
                                        .await
                                        .map_err(|e| {
                                            EngineError::execution_error(e.to_string())
                                        })?
                                } else {
                                    drop(tx_guard);
                                    col.count_documents(filter).await.map_err(|e| {
                                        EngineError::execution_error(e.to_string())
                                    })?
                                };

                                let execution_time_ms =
                                    start.elapsed().as_micros() as f64 / 1000.0;
                                return Ok(QueryResult {
                                    columns: vec![ColumnInfo {
                                        name: "count".into(),
                                        data_type: "int".into(),
                                        nullable: false,
                                        masked: false,
                                    }],
                                    rows: vec![QRow {
                                        values: vec![Value::Int(count as i64)],
                                    }],
                                    affected_rows: None,
                                    execution_time_ms,
                                });
                            }
                            "listindexes" => {
                                use futures::TryStreamExt;
                                let (database, collection, _) = Self::read_target(&parsed)?;
                                let indexes = client
                                    .database(&database)
                                    .run_cursor_command(doc! { "listIndexes": collection })
                                    .await
                                    .map_err(|e| EngineError::execution_error(e.to_string()))?
                                    .try_collect::<Vec<Document>>()
                                    .await
                                    .map_err(|e| EngineError::execution_error(e.to_string()))?;
                                return Ok(QueryResult {
                                    columns: Self::document_column_info(),
                                    rows: indexes.iter().map(Self::document_to_row).collect(),
                                    affected_rows: None,
                                    execution_time_ms: start.elapsed().as_micros() as f64 / 1000.0,
                                });
                            }
                            "distinct" => {
                                let (database, collection_name, filter) =
                                    Self::read_target(&parsed)?;
                                let field = parsed
                                    .get("field")
                                    .or_else(|| parsed.get("key"))
                                    .and_then(|v| v.as_str())
                                    .ok_or_else(|| {
                                        EngineError::syntax_error(
                                            "distinct requires a 'field' naming the column to read distinct values from",
                                        )
                                    })?;
                                let col = client
                                    .database(&database)
                                    .collection::<Document>(&collection_name);

                                let mut tx_guard =
                                    mongo_session.transaction_session.lock().await;
                                let values = if let Some(txn) = tx_guard.as_mut() {
                                    col.distinct(field, filter)
                                        .session(&mut *txn)
                                        .await
                                        .map_err(|e| {
                                            EngineError::execution_error(e.to_string())
                                        })?
                                } else {
                                    drop(tx_guard);
                                    col.distinct(field, filter).await.map_err(|e| {
                                        EngineError::execution_error(e.to_string())
                                    })?
                                };

                                let execution_time_ms =
                                    start.elapsed().as_micros() as f64 / 1000.0;
                                let rows: Vec<QRow> = values
                                    .into_iter()
                                    .map(|b| QRow {
                                        values: vec![Value::Json(
                                            serde_json::to_value(&b)
                                                .unwrap_or(serde_json::Value::Null),
                                        )],
                                    })
                                    .collect();
                                return Ok(QueryResult {
                                    columns: vec![ColumnInfo {
                                        name: field.into(),
                                        data_type: "json".into(),
                                        nullable: true,
                                        masked: false,
                                    }],
                                    rows,
                                    affected_rows: None,
                                    execution_time_ms,
                                });
                            }
                            _ => {
                                return Err(EngineError::syntax_error(format!(
                                    "Unsupported operation: '{}'. Supported: find, find_one, count, distinct, aggregate, insert_one, insert_many, update_one, update_many, replace_one, delete_one, delete_many, create_collection, drop_collection, drop_database",
                                    operation
                                )));
                            }
                        }
                    }
                }

                let (database, collection_name, filter) = Self::read_target(&parsed)?;
                let options = Self::find_options(&parsed)?;

                let collection = client.database(&database).collection::<Document>(&collection_name);

                let mut tx_guard = mongo_session.transaction_session.lock().await;
                let documents = if let Some(txn) = tx_guard.as_mut() {
                    let mut cursor = collection
                        .find(filter)
                        .with_options(options)
                        .session(&mut *txn)
                        .await
                        .map_err(|e| EngineError::execution_error(e.to_string()))?;

                    let mut documents: Vec<Document> = Vec::new();
                    while let Some(doc_result) = cursor.next(&mut *txn).await {
                        let doc = doc_result
                            .map_err(|e| EngineError::execution_error(e.to_string()))?;
                        if documents.len() >= MAX_NON_STREAMING_ROWS {
                            return Err(too_many_rows_error());
                        }
                        documents.push(doc);
                    }
                    documents
                } else {
                    drop(tx_guard);
                    let mut cursor = collection
                        .find(filter)
                        .with_options(options)
                        .await
                        .map_err(|e| EngineError::execution_error(e.to_string()))?;

                    let mut documents: Vec<Document> = Vec::new();
                    use futures::TryStreamExt;
                    while let Some(doc) = cursor
                        .try_next()
                        .await
                        .map_err(|e| EngineError::execution_error(e.to_string()))?
                    {
                        if documents.len() >= MAX_NON_STREAMING_ROWS {
                            return Err(too_many_rows_error());
                        }
                        documents.push(doc);
                    }
                    documents
                };

                let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;

                let columns = Self::document_column_info();

                if documents.is_empty() {
                    return Ok(QueryResult {
                        columns,
                        rows: Vec::new(),
                        affected_rows: None,
                        execution_time_ms,
                    });
                }
                let rows: Vec<QRow> = documents.iter().map(Self::document_to_row).collect();

                Ok(QueryResult {
                    columns,
                    rows,
                    affected_rows: None,
                    execution_time_ms,
                })
            },
            abort_reg,
        )
        .await;

        {
            let mut active = self.active_queries.lock().await;
            active.remove(&query_id);
        }

        match result {
            Ok(inner) => inner,
            Err(_) => Err(EngineError::Cancelled),
        }
    }

    async fn describe_table(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
    ) -> EngineResult<TableSchema> {
        let mongo_session = self.get_session(session).await?;

        let collection = mongo_session
            .client
            .database(&namespace.database)
            .collection::<Document>(table);

        let mut tx_guard = mongo_session.transaction_session.lock().await;
        if let Some(txn) = tx_guard.as_mut() {
            // MongoDB is schemaless — sample up to 100 documents to derive a synthetic schema.
            let mut cursor = collection
                .find(doc! {})
                .limit(100)
                .session(&mut *txn)
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?;

            let mut documents: Vec<Document> = Vec::new();
            while let Some(doc_result) = cursor.next(&mut *txn).await {
                let doc = doc_result.map_err(|e| EngineError::execution_error(e.to_string()))?;
                documents.push(doc);
            }

            let mut fields: std::collections::HashMap<String, String> =
                std::collections::HashMap::new();
            for doc in &documents {
                for (key, value) in doc.iter() {
                    if !fields.contains_key(key) {
                        let type_name = match value {
                            mongodb::bson::Bson::Null => "null",
                            mongodb::bson::Bson::Boolean(_) => "boolean",
                            mongodb::bson::Bson::Int32(_) => "int32",
                            mongodb::bson::Bson::Int64(_) => "int64",
                            mongodb::bson::Bson::Double(_) => "double",
                            mongodb::bson::Bson::String(_) => "string",
                            mongodb::bson::Bson::ObjectId(_) => "ObjectId",
                            mongodb::bson::Bson::DateTime(_) => "datetime",
                            mongodb::bson::Bson::Array(_) => "array",
                            mongodb::bson::Bson::Document(_) => "document",
                            mongodb::bson::Bson::Binary(_) => "binary",
                            _ => "mixed",
                        };
                        fields.insert(key.clone(), type_name.to_string());
                    }
                }
            }

            // _id is always pinned first; the rest of the columns are alphabetical.
            let mut columns: Vec<TableColumn> = fields
                .into_iter()
                .map(|(name, data_type)| TableColumn {
                    is_primary_key: name == "_id",
                    is_auto_increment: false,
                    name,
                    data_type,
                    nullable: true,
                    default_value: None,
                    ..Default::default()
                })
                .collect();

            columns.sort_by(|a, b| {
                if a.name == "_id" {
                    std::cmp::Ordering::Less
                } else if b.name == "_id" {
                    std::cmp::Ordering::Greater
                } else {
                    a.name.cmp(&b.name)
                }
            });

            let count = collection
                .count_documents(doc! {})
                .session(&mut *txn)
                .await
                .ok();

            let mut index_cursor = collection
                .list_indexes()
                .session(&mut *txn)
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?;

            let mut indexes: Vec<TableIndex> = Vec::new();
            while let Some(index_result) = index_cursor.next(&mut *txn).await {
                let index_model =
                    index_result.map_err(|e| EngineError::execution_error(e.to_string()))?;
                let name = index_model
                    .options
                    .as_ref()
                    .and_then(|o| o.name.clone())
                    .unwrap_or_else(|| "unknown".to_string());
                let columns: Vec<String> = index_model
                    .keys
                    .iter()
                    .map(|(k, _)| k.to_string())
                    .collect();
                let is_unique = index_model
                    .options
                    .as_ref()
                    .and_then(|o| o.unique)
                    .unwrap_or(false);
                let is_primary = name == "_id_";
                let index_type = infer_mongo_index_type(&index_model.keys);
                indexes.push(TableIndex {
                    name,
                    columns,
                    is_unique,
                    is_primary,
                    index_type,
                    ..Default::default()
                });
            }

            return Ok(TableSchema {
                columns,
                primary_key: Some(vec!["_id".to_string()]),
                foreign_keys: Vec::new(),
                row_count_estimate: count,
                indexes,
                ..Default::default()
            });
        }

        drop(tx_guard);

        // MongoDB is schemaless — sample up to 100 documents to derive a synthetic schema.
        use futures::TryStreamExt;
        let cursor = collection
            .find(doc! {})
            .limit(100)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let documents: Vec<Document> = cursor
            .try_collect()
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let mut fields: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        for doc in &documents {
            for (key, value) in doc.iter() {
                if !fields.contains_key(key) {
                    let type_name = match value {
                        mongodb::bson::Bson::Null => "null",
                        mongodb::bson::Bson::Boolean(_) => "boolean",
                        mongodb::bson::Bson::Int32(_) => "int32",
                        mongodb::bson::Bson::Int64(_) => "int64",
                        mongodb::bson::Bson::Double(_) => "double",
                        mongodb::bson::Bson::String(_) => "string",
                        mongodb::bson::Bson::ObjectId(_) => "ObjectId",
                        mongodb::bson::Bson::DateTime(_) => "datetime",
                        mongodb::bson::Bson::Array(_) => "array",
                        mongodb::bson::Bson::Document(_) => "document",
                        mongodb::bson::Bson::Binary(_) => "binary",
                        _ => "mixed",
                    };
                    fields.insert(key.clone(), type_name.to_string());
                }
            }
        }

        // _id is always pinned first; the rest of the columns are alphabetical.
        let mut columns: Vec<TableColumn> = fields
            .into_iter()
            .map(|(name, data_type)| TableColumn {
                is_primary_key: name == "_id",
                is_auto_increment: false,
                name,
                data_type,
                nullable: true,
                default_value: None,
                ..Default::default()
            })
            .collect();

        columns.sort_by(|a, b| {
            if a.name == "_id" {
                std::cmp::Ordering::Less
            } else if b.name == "_id" {
                std::cmp::Ordering::Greater
            } else {
                a.name.cmp(&b.name)
            }
        });

        let count = collection.estimated_document_count().await.ok();

        let mut index_cursor = collection
            .list_indexes()
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let mut indexes: Vec<TableIndex> = Vec::new();
        while let Some(index_model) = index_cursor
            .try_next()
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?
        {
            let name = index_model
                .options
                .as_ref()
                .and_then(|o| o.name.clone())
                .unwrap_or_else(|| "unknown".to_string());
            let columns: Vec<String> = index_model
                .keys
                .iter()
                .map(|(k, _)| k.to_string())
                .collect();
            let is_unique = index_model
                .options
                .as_ref()
                .and_then(|o| o.unique)
                .unwrap_or(false);
            let is_primary = name == "_id_";
            let index_type = infer_mongo_index_type(&index_model.keys);
            indexes.push(TableIndex {
                name,
                columns,
                is_unique,
                is_primary,
                index_type,
                ..Default::default()
            });
        }

        Ok(TableSchema {
            columns,
            primary_key: Some(vec!["_id".to_string()]),
            foreign_keys: Vec::new(),
            row_count_estimate: count,
            indexes,
            ..Default::default()
        })
    }

    async fn preview_table(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
        limit: u32,
    ) -> EngineResult<QueryResult> {
        let mongo_session = self.get_session(session).await?;

        let start = Instant::now();

        let collection = mongo_session
            .client
            .database(&namespace.database)
            .collection::<Document>(table);

        let mut tx_guard = mongo_session.transaction_session.lock().await;
        let documents = if let Some(txn) = tx_guard.as_mut() {
            let mut cursor = collection
                .find(doc! {})
                .limit(limit as i64)
                .session(&mut *txn)
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?;

            let mut documents: Vec<Document> = Vec::new();
            while let Some(doc_result) = cursor.next(&mut *txn).await {
                let doc = doc_result.map_err(|e| EngineError::execution_error(e.to_string()))?;
                documents.push(doc);
            }
            documents
        } else {
            drop(tx_guard);
            let mut cursor = collection
                .find(doc! {})
                .limit(limit as i64)
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?;

            let mut documents: Vec<Document> = Vec::new();
            use futures::TryStreamExt;
            while let Some(doc) = cursor
                .try_next()
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?
            {
                documents.push(doc);
            }
            documents
        };

        let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;

        if documents.is_empty() {
            return Ok(QueryResult {
                columns: Vec::new(),
                rows: Vec::new(),
                affected_rows: None,
                execution_time_ms,
            });
        }

        let columns = Self::document_column_info();
        let rows: Vec<QRow> = documents.iter().map(Self::document_to_row).collect();

        Ok(QueryResult {
            columns,
            rows,
            affected_rows: None,
            execution_time_ms,
        })
    }

    async fn query_table(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
        options: TableQueryOptions,
    ) -> EngineResult<PaginatedQueryResult> {
        let mongo_session = self.get_session(session).await?;

        let start = Instant::now();

        let collection = mongo_session
            .client
            .database(&namespace.database)
            .collection::<Document>(table);

        let page = options.effective_page();
        let page_size = options.effective_page_size();
        let fetch_size = options.fetch_size();
        let offset = options.offset();

        tracing::info!(
            "MongoDB query_table: page={}, page_size={}, offset={}, table={}",
            page,
            page_size,
            offset,
            table
        );

        let mut filter_doc = Document::new();
        // `like` conditions are expressed via `$expr`/`$regexMatch` over a
        // `$toString` of the field so they match any BSON type (numbers,
        // booleans, dates…), not just string fields. Collected here and merged
        // into a single `$and` so multiple `like` columns don't collide.
        let mut like_exprs: Vec<Document> = Vec::new();
        // Apart from each other: two filters may be on the same field.
        let mut and_clauses: Vec<mongodb::bson::Bson> = Vec::new();

        if let Some(filters) = &options.filters {
            for filter in filters {
                let bson_value = Self::value_to_bson(&filter.value);

                // `$text` lives at the top level of the query document and applies across all fields
                // covered by the text index — emit only once, regardless of the source column.
                if matches!(filter.operator, FilterOperator::Text) {
                    if filter_doc.contains_key("$text") {
                        continue;
                    }
                    let search = filter.value.as_text().ok_or_else(|| {
                        EngineError::syntax_error(
                            "text operator requires a string value in 'value'",
                        )
                    })?;
                    let mut text_doc = doc! { "$search": search.to_string() };
                    // sanitized_text_language enforces `[a-z_]{1,32}`; empty means server default.
                    let lang = filter.options.sanitized_text_language("");
                    if !lang.is_empty() {
                        text_doc.insert("$language", lang);
                    }
                    filter_doc.insert("$text", text_doc);
                    continue;
                }

                // The field name is interpolated into aggregation expressions
                // (`$field`) and used as a BSON key below, so reject anything
                // outside a safe identifier charset to prevent injection.
                if !Self::is_valid_field_name(&filter.column) {
                    return Err(EngineError::syntax_error(format!(
                        "Invalid field name in filter: {}",
                        filter.column
                    )));
                }

                let condition = match filter.operator {
                    // Twenty-four digits may be an identifier or a text.
                    FilterOperator::Eq | FilterOperator::Neq
                        if matches!(bson_value, mongodb::bson::Bson::ObjectId(_)) =>
                    {
                        let either = [bson_value, Self::written_bson(&filter.value)];
                        let operator = match filter.operator {
                            FilterOperator::Eq => "$in",
                            _ => "$nin",
                        };
                        doc! { operator: either.to_vec() }.into()
                    }
                    FilterOperator::Eq => bson_value,
                    FilterOperator::Neq => {
                        mongodb::bson::Bson::Document(doc! { "$ne": bson_value })
                    }
                    FilterOperator::Gt => mongodb::bson::Bson::Document(doc! { "$gt": bson_value }),
                    FilterOperator::Gte => {
                        mongodb::bson::Bson::Document(doc! { "$gte": bson_value })
                    }
                    FilterOperator::Lt => mongodb::bson::Bson::Document(doc! { "$lt": bson_value }),
                    FilterOperator::Lte => {
                        mongodb::bson::Bson::Document(doc! { "$lte": bson_value })
                    }
                    FilterOperator::Like => {
                        if let mongodb::bson::Bson::String(s) = &bson_value {
                            // Escape regex metacharacters first so only the LIKE
                            // wildcards (`%`, `_`) carry pattern meaning — avoids
                            // ReDoS and over-matching from user-supplied input.
                            let pattern =
                                Self::escape_regex(s).replace('%', ".*").replace('_', ".");
                            like_exprs.push(doc! {
                                "$regexMatch": {
                                    "input": {
                                        "$ifNull": [
                                            { "$toString": format!("${}", filter.column) },
                                            "",
                                        ],
                                    },
                                    "regex": pattern,
                                    "options": "i",
                                }
                            });
                            continue;
                        }
                        bson_value
                    }
                    FilterOperator::IsNull => {
                        mongodb::bson::Bson::Document(doc! { "$eq": mongodb::bson::Bson::Null })
                    }
                    FilterOperator::IsNotNull => {
                        mongodb::bson::Bson::Document(doc! { "$ne": mongodb::bson::Bson::Null })
                    }
                    FilterOperator::Regex => {
                        // Flags are restricted to the `imxs` subset MongoDB accepts.
                        let pattern = filter.value.as_text().ok_or_else(|| {
                            EngineError::syntax_error(
                                "regex operator requires a string value in 'value'",
                            )
                        })?;
                        let flags = filter.options.sanitized_regex_flags();
                        mongodb::bson::Bson::Document(
                            doc! { "$regex": pattern.to_string(), "$options": flags },
                        )
                    }
                    FilterOperator::Text => unreachable!("handled above"),
                };

                and_clauses.push(doc! { &filter.column: condition }.into());
            }
        }

        and_clauses.extend(
            like_exprs
                .into_iter()
                .map(|expr| doc! { "$expr": expr }.into()),
        );
        if !and_clauses.is_empty() {
            filter_doc.insert("$and", and_clauses);
        }

        // `_id` is unique and always present, so it is the tie-breaker unless
        // the caller names another unique key.
        let unique_key: Vec<String> = options
            .effective_keyset_columns()
            .map(<[String]>::to_vec)
            .unwrap_or_else(|| vec!["_id".to_string()]);
        let keyset = KeysetPlan::new(
            options.sort_column.as_deref(),
            matches!(options.sort_direction, Some(SortDirection::Desc)),
            Some(&unique_key),
        );

        let mut tx_guard = mongo_session.transaction_session.lock().await;
        let (total_rows, estimate, documents) = if let Some(txn) = tx_guard.as_mut() {
            if let Some(search_term) = options.effective_search() {
                let conditions = if let Some(scope) = options.effective_search_columns() {
                    // Caller-supplied scope: no sampling round-trip, and no
                    // dependency on the first document happening to carry every
                    // field a heterogeneous collection may hold.
                    Self::regex_conditions(&options, search_term, scope.iter().map(String::as_str))
                } else {
                    let sample_doc = collection
                        .find_one(doc! {})
                        .session(&mut *txn)
                        .await
                        .map_err(|e| EngineError::execution_error(e.to_string()))?;
                    let keys: Vec<String> = sample_doc
                        .map(|doc| {
                            doc.iter()
                                .filter(|(_, value)| {
                                    matches!(value, mongodb::bson::Bson::String(_))
                                })
                                .map(|(key, _)| key.to_string())
                                .collect()
                        })
                        .unwrap_or_default();
                    Self::regex_conditions(&options, search_term, keys.iter().map(String::as_str))
                };

                if !conditions.is_empty() {
                    filter_doc.insert("$or", conditions);
                }
            }

            let total_rows = if options.wants_exact_total() {
                Some(
                    collection
                        .count_documents(filter_doc.clone())
                        .session(&mut *txn)
                        .await
                        .map_err(|e| EngineError::execution_error(e.to_string()))?,
                )
            } else {
                None
            };

            let mut find_options = FindOptions::builder()
                .skip(options.rows_to_skip())
                .limit(Some(fetch_size as i64))
                .build();

            if let Some(plan) = keyset.as_ref() {
                let mut sort = Document::new();
                for key in plan.keys() {
                    sort.insert(key.column.clone(), if key.descending { -1 } else { 1 });
                }
                find_options.sort = Some(sort);
                if let Some(encoded) = options.cursor.as_deref() {
                    let boundary = plan.decode(encoded)?.values;
                    let clause = Self::keyset_filter(plan, &boundary)?;
                    filter_doc = doc! { "$and": [filter_doc, clause] };
                }
            }

            let mut cursor = collection
                .find(filter_doc)
                .with_options(find_options)
                .session(&mut *txn)
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?;

            let mut documents: Vec<Document> = Vec::new();
            while let Some(doc_result) = cursor.next(&mut *txn).await {
                let doc = doc_result.map_err(|e| EngineError::execution_error(e.to_string()))?;
                documents.push(doc);
            }

            (total_rows, None, documents)
        } else {
            drop(tx_guard);

            if let Some(search_term) = options.effective_search() {
                let conditions = if let Some(scope) = options.effective_search_columns() {
                    Self::regex_conditions(&options, search_term, scope.iter().map(String::as_str))
                } else {
                    let sample_doc = collection
                        .find_one(doc! {})
                        .await
                        .map_err(|e| EngineError::execution_error(e.to_string()))?;
                    let keys: Vec<String> = sample_doc
                        .map(|doc| {
                            doc.iter()
                                .filter(|(_, value)| {
                                    matches!(value, mongodb::bson::Bson::String(_))
                                })
                                .map(|(key, _)| key.to_string())
                                .collect()
                        })
                        .unwrap_or_default();
                    Self::regex_conditions(&options, search_term, keys.iter().map(String::as_str))
                };

                if !conditions.is_empty() {
                    filter_doc.insert("$or", conditions);
                }
            }

            let total_rows = if options.wants_exact_total() {
                // Registered like any other operation so `cancel` can abort the
                // wait. MongoDB keeps counting server-side, which is exactly
                // what `CancelSupport::BestEffort` announces.
                let (abort_handle, abort_reg) = AbortHandle::new_pair();
                if let Some(qid) = options.query_id {
                    self.active_queries
                        .lock()
                        .await
                        .insert(qid, (session, abort_handle));
                }
                let counted = Abortable::new(
                    std::future::IntoFuture::into_future(
                        collection.count_documents(filter_doc.clone()),
                    ),
                    abort_reg,
                )
                .await;
                if let Some(qid) = options.query_id {
                    self.active_queries.lock().await.remove(&qid);
                }
                match counted {
                    Ok(Ok(count)) => Some(count),
                    Ok(Err(e)) => return Err(EngineError::execution_error(e.to_string())),
                    Err(_) => return Err(EngineError::execution_error("Count cancelled")),
                }
            } else {
                None
            };

            let mut find_options = FindOptions::builder()
                .skip(options.rows_to_skip())
                .limit(Some(fetch_size as i64))
                .build();

            if let Some(plan) = keyset.as_ref() {
                let mut sort = Document::new();
                for key in plan.keys() {
                    sort.insert(key.column.clone(), if key.descending { -1 } else { 1 });
                }
                find_options.sort = Some(sort);
                if let Some(encoded) = options.cursor.as_deref() {
                    let boundary = plan.decode(encoded)?.values;
                    let clause = Self::keyset_filter(plan, &boundary)?;
                    filter_doc = doc! { "$and": [filter_doc, clause] };
                }
            }

            use futures::TryStreamExt;
            let cursor = collection
                .find(filter_doc)
                .with_options(find_options)
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?;

            let documents: Vec<Document> = cursor
                .try_collect()
                .await
                .map_err(|e| EngineError::execution_error(e.to_string()))?;

            // `estimatedDocumentCount` reads collection metadata and ignores
            // any filter, so it is only asked for when nothing narrows the view.
            let estimate = if total_rows.is_none()
                && options.wants_any_total()
                && options.estimate_matches_scope()
            {
                collection.estimated_document_count().await.ok()
            } else {
                None
            };

            (total_rows, estimate, documents)
        };

        tracing::info!(
            "MongoDB query_table: found {} documents, total_rows={:?}",
            documents.len(),
            total_rows
        );

        let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;

        let result = if documents.is_empty() {
            QueryResult {
                columns: Vec::new(),
                rows: Vec::new(),
                affected_rows: None,
                execution_time_ms,
            }
        } else {
            let columns = Self::document_column_info();
            let rows: Vec<QRow> = documents.iter().map(Self::document_to_row).collect();
            QueryResult {
                columns,
                rows,
                affected_rows: None,
                execution_time_ms,
            }
        };

        let mut paginated =
            PaginatedQueryResult::from_optional_total(result, total_rows, page, page_size)
                .with_estimate(estimate, None);

        if let Some(plan) = keyset.as_ref().filter(|_| options.keyset_applies()) {
            // From the boundary document rather than the rendered row: this
            // driver projects a single `document` column, so the key fields are
            // inside the JSON and never column names.
            let kept = documents.len().min(page_size as usize);
            let next_cursor = paginated
                .has_more
                .then(|| kept.checked_sub(1).and_then(|last| documents.get(last)))
                .flatten()
                .and_then(|boundary| Self::cursor_from_document(plan, boundary));
            paginated = paginated.with_keyset(next_cursor);
        }

        Ok(paginated)
    }

    async fn cancel(&self, session: SessionId, query_id: Option<QueryId>) -> EngineResult<()> {
        let _ = self.get_session(session).await?;

        let mut active = self.active_queries.lock().await;

        if let Some(qid) = query_id {
            if let Some((sid, handle)) = active.get(&qid) {
                if *sid == session {
                    handle.abort();
                    active.remove(&qid);
                    return Ok(());
                }
            }
            return Err(EngineError::execution_error("Query not found"));
        }

        let to_cancel: Vec<QueryId> = active
            .iter()
            .filter_map(|(qid, (sid, _))| if *sid == session { Some(*qid) } else { None })
            .collect();

        for qid in to_cancel {
            if let Some((_, handle)) = active.remove(&qid) {
                handle.abort();
            }
        }

        Ok(())
    }

    fn pagination_capability(&self) -> PaginationCapability {
        PaginationCapability {
            keyset: true,
            requires_unique_key: true,
            supports_backward: false,
            snapshot: SnapshotSupport::None,
            max_offset_window: None,
        }
    }

    fn cancel_support(&self) -> CancelSupport {
        CancelSupport::BestEffort
    }

    // MongoDB transactions require a replica set or sharded cluster; standalone instances reject them.
    async fn begin_transaction(&self, session: SessionId) -> EngineResult<()> {
        let mongo_session = self.get_session(session).await?;

        if !mongo_session.supports_transactions {
            return Err(EngineError::not_supported(
                "MongoDB transactions require a replica set or sharded cluster. Standalone instances do not support transactions.",
            ));
        }

        let mut tx_guard = mongo_session.transaction_session.lock().await;

        if tx_guard.is_some() {
            return Err(EngineError::transaction_error(
                "A transaction is already active on this session",
            ));
        }

        let mut client_session = mongo_session.client.start_session().await.map_err(|e| {
            EngineError::execution_error(format!("Failed to start MongoDB session: {}", e))
        })?;

        client_session.start_transaction().await.map_err(|e| {
            EngineError::execution_error(format!("Failed to begin MongoDB transaction: {}", e))
        })?;

        *tx_guard = Some(client_session);
        Ok(())
    }

    async fn commit(&self, session: SessionId) -> EngineResult<()> {
        let mongo_session = self.get_session(session).await?;
        let mut tx_guard = mongo_session.transaction_session.lock().await;

        let mut client_session = tx_guard
            .take()
            .ok_or_else(|| EngineError::transaction_error("No active transaction to commit"))?;

        client_session.commit_transaction().await.map_err(|e| {
            EngineError::execution_error(format!("Failed to commit MongoDB transaction: {}", e))
        })?;

        Ok(())
    }

    async fn rollback(&self, session: SessionId) -> EngineResult<()> {
        let mongo_session = self.get_session(session).await?;
        let mut tx_guard = mongo_session.transaction_session.lock().await;

        let mut client_session = tx_guard
            .take()
            .ok_or_else(|| EngineError::transaction_error("No active transaction to rollback"))?;

        client_session.abort_transaction().await.map_err(|e| {
            EngineError::execution_error(format!("Failed to rollback MongoDB transaction: {}", e))
        })?;

        Ok(())
    }

    async fn supports_transactions_for_session(&self, session: SessionId) -> bool {
        let sessions = self.sessions.read().await;
        sessions
            .get(&session)
            .map(|mongo_session| mongo_session.supports_transactions)
            .unwrap_or(false)
    }

    fn supports_transactions(&self) -> bool {
        true
    }

    async fn insert_row(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
        data: &QRowData,
    ) -> EngineResult<QueryResult> {
        let mongo_session = self.get_session(session).await?;

        let start = Instant::now();

        let collection = mongo_session
            .client
            .database(&namespace.database)
            .collection::<Document>(table);

        let doc = Self::row_data_to_document(data);

        let mut tx_guard = mongo_session.transaction_session.lock().await;
        let insert_result = if let Some(txn) = tx_guard.as_mut() {
            collection.insert_one(doc).session(&mut *txn).await
        } else {
            drop(tx_guard);
            collection.insert_one(doc).await
        };

        insert_result.map_err(|e| {
            tracing::error!("MongoDB: Insert failed: {}", e);
            EngineError::execution_error(e.to_string())
        })?;

        let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;

        Ok(QueryResult::with_affected_rows(1, execution_time_ms))
    }

    async fn update_row(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
        primary_key: &QRowData,
        data: &QRowData,
    ) -> EngineResult<QueryResult> {
        if primary_key.columns.is_empty() {
            return Err(EngineError::execution_error(
                "Primary key required for update operations".to_string(),
            ));
        }

        if data.columns.is_empty() {
            return Ok(QueryResult::with_affected_rows(0, 0.0));
        }

        let mongo_session = self.get_session(session).await?;

        let start = Instant::now();

        let collection = mongo_session
            .client
            .database(&namespace.database)
            .collection::<Document>(table);

        let filter = Self::key_filter(primary_key);

        let mut update_doc = Self::row_data_to_document(data);
        let mut tx_guard = mongo_session.transaction_session.lock().await;
        let find = collection.find_one(filter.clone());
        let current = match tx_guard.as_mut() {
            Some(txn) => find.session(&mut *txn).await,
            None => find.await,
        }
        .map_err(|e| EngineError::execution_error(e.to_string()))?;
        for (key, value) in update_doc.iter_mut() {
            if let Some(old) = current.as_ref().and_then(|document| document.get(key)) {
                Self::keep_types(value, old);
            }
        }
        let (removed, set): (Document, Document) = update_doc
            .into_iter()
            .partition(|(_, value)| *value == Bson::Document(doc! { REMOVED_FIELD: true }));
        let mut update = Document::new();
        for (operator, fields) in [("$set", set), ("$unset", removed)] {
            if !fields.is_empty() {
                update.insert(operator, fields);
            }
        }

        let result = if let Some(txn) = tx_guard.as_mut() {
            collection
                .update_one(filter, update)
                .session(&mut *txn)
                .await
        } else {
            drop(tx_guard);
            collection.update_one(filter, update).await
        }
        .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;

        Ok(QueryResult::with_affected_rows(
            result.matched_count,
            execution_time_ms,
        ))
    }

    async fn delete_row(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
        primary_key: &QRowData,
    ) -> EngineResult<QueryResult> {
        if primary_key.columns.is_empty() {
            return Err(EngineError::execution_error(
                "Primary key required for delete operations".to_string(),
            ));
        }

        let mongo_session = self.get_session(session).await?;

        let start = Instant::now();

        let collection = mongo_session
            .client
            .database(&namespace.database)
            .collection::<Document>(table);

        let filter = Self::key_filter(primary_key);

        let mut tx_guard = mongo_session.transaction_session.lock().await;
        let result = if let Some(txn) = tx_guard.as_mut() {
            collection.delete_one(filter).session(&mut *txn).await
        } else {
            drop(tx_guard);
            collection.delete_one(filter).await
        }
        .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;

        Ok(QueryResult::with_affected_rows(
            result.deleted_count,
            execution_time_ms,
        ))
    }

    fn supports_mutations(&self) -> bool {
        true
    }

    fn supports_streaming(&self) -> bool {
        true
    }

    fn supports_maintenance(&self) -> bool {
        true
    }

    async fn list_maintenance_operations(
        &self,
        _session: SessionId,
        _namespace: &Namespace,
        _table: &str,
    ) -> EngineResult<Vec<MaintenanceOperationInfo>> {
        Ok(vec![
            MaintenanceOperationInfo {
                operation: MaintenanceOperationType::Compact,
                is_heavy: true,
                has_options: false,
            },
            MaintenanceOperationInfo {
                operation: MaintenanceOperationType::Validate,
                is_heavy: false,
                has_options: false,
            },
        ])
    }

    async fn run_maintenance(
        &self,
        session: SessionId,
        namespace: &Namespace,
        table: &str,
        request: &MaintenanceRequest,
    ) -> EngineResult<MaintenanceResult> {
        let mongo_session = self.get_session(session).await?;
        let db = mongo_session.client.database(&namespace.database);

        let (command, label) = match request.operation {
            MaintenanceOperationType::Compact => {
                (doc! { "compact": table }, format!("compact('{table}')"))
            }
            MaintenanceOperationType::Validate => {
                (doc! { "validate": table }, format!("validate('{table}')"))
            }
            _ => {
                return Err(EngineError::not_supported(
                    "Operation not supported for MongoDB",
                ));
            }
        };

        let start = Instant::now();

        let result = db
            .run_command(command)
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;

        let ok = result.get_f64("ok").unwrap_or(0.0);
        let success = ok == 1.0;

        let mut messages = Vec::new();

        if request.operation == MaintenanceOperationType::Validate {
            if let Some(valid) = result.get_bool("valid").ok() {
                messages.push(MaintenanceMessage {
                    level: if valid {
                        MaintenanceMessageLevel::Status
                    } else {
                        MaintenanceMessageLevel::Error
                    },
                    text: format!("Valid: {valid}"),
                });
            }
            if let Some(ns) = result.get_str("ns").ok() {
                messages.push(MaintenanceMessage {
                    level: MaintenanceMessageLevel::Info,
                    text: format!("Namespace: {ns}"),
                });
            }
        }

        if messages.is_empty() {
            messages.push(MaintenanceMessage {
                level: if success {
                    MaintenanceMessageLevel::Info
                } else {
                    MaintenanceMessageLevel::Error
                },
                text: if success {
                    "Operation completed successfully".into()
                } else {
                    format!("Operation failed: {}", result)
                },
            });
        }

        Ok(MaintenanceResult {
            executed_command: label,
            messages,
            execution_time_ms,
            success,
        })
    }

    fn supports_truncate_all(&self) -> bool {
        true
    }

    async fn truncate_all(
        &self,
        session: SessionId,
        namespace: &Namespace,
    ) -> EngineResult<TruncateAllResult> {
        let mongo_session = self.get_session(session).await?;
        let db = mongo_session.client.database(&namespace.database);

        let names = db
            .list_collection_names()
            .await
            .map_err(|e| EngineError::execution_error(e.to_string()))?;

        if names.is_empty() {
            return Ok(TruncateAllResult {
                executed_command: String::new(),
                truncated_tables: Vec::new(),
                messages: vec![MaintenanceMessage {
                    level: MaintenanceMessageLevel::Info,
                    text: "No collections to truncate".into(),
                }],
                execution_time_ms: 0.0,
                success: true,
            });
        }

        let start = Instant::now();
        let mut tx_guard = mongo_session.transaction_session.lock().await;
        let mut truncated = Vec::with_capacity(names.len());
        for name in &names {
            let col = db.collection::<Document>(name.as_str());
            if let Some(txn) = tx_guard.as_mut() {
                col.delete_many(Document::new())
                    .session(&mut *txn)
                    .await
                    .map_err(|e| EngineError::execution_error(e.to_string()))?;
            } else {
                col.delete_many(Document::new())
                    .await
                    .map_err(|e| EngineError::execution_error(e.to_string()))?;
            }
            truncated.push(name.clone());
        }
        drop(tx_guard);

        let execution_time_ms = start.elapsed().as_micros() as f64 / 1000.0;
        let count = truncated.len();

        Ok(TruncateAllResult {
            executed_command: format!("delete_many({{}}) x {count}"),
            truncated_tables: truncated,
            messages: vec![MaintenanceMessage {
                level: MaintenanceMessageLevel::Info,
                text: format!("Emptied {count} collection(s)"),
            }],
            execution_time_ms,
            success: true,
        })
    }
}

/// Infer a MongoDB index type from its key document. Returns the first
/// string value found (e.g. `"text"`, `"2dsphere"`, `"2d"`, `"hashed"`).
/// Returns `None` for ordinary ascending/descending compound indexes.
fn infer_mongo_index_type(keys: &Document) -> Option<String> {
    for (_, value) in keys {
        if let Bson::String(s) = value {
            return Some(s.clone());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_ca_is_rejected_when_the_file_is_missing() {
        let mut options = ClientOptions::default();
        let config = ConnectionConfig {
            ssl: true,
            ssl_ca_cert: Some("/nonexistent/rds-combined-ca-bundle.pem".to_string()),
            ..Default::default()
        };
        let err = MongoDriver::apply_custom_ca(&mut options, &config).unwrap_err();
        assert!(err.to_string().contains("CA certificate"));
    }

    #[test]
    fn custom_ca_switches_tls_to_the_given_bundle() {
        let path = std::env::temp_dir().join(format!("qoredb_ca_{}.pem", uuid::Uuid::new_v4()));
        std::fs::write(&path, b"-- only the path is read at this stage --").unwrap();

        let mut options = ClientOptions::default();
        let config = ConnectionConfig {
            ssl: true,
            ssl_ca_cert: Some(path.to_string_lossy().to_string()),
            ..Default::default()
        };
        MongoDriver::apply_custom_ca(&mut options, &config).unwrap();
        assert!(matches!(options.tls, Some(Tls::Enabled(_))));

        let _ = std::fs::remove_file(&path);
    }

    /// No bundle configured must leave the system trust store in place rather
    /// than silently weakening verification.
    #[test]
    fn no_ca_configured_leaves_tls_untouched() {
        let mut options = ClientOptions::default();
        let config = ConnectionConfig {
            ssl: true,
            ssl_ca_cert: None,
            ssl_client_cert: None,
            ssl_client_key: None,
            ..Default::default()
        };
        MongoDriver::apply_custom_ca(&mut options, &config).unwrap();
        assert!(options.tls.is_none());
    }
}
