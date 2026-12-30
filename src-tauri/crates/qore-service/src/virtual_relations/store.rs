// SPDX-License-Identifier: Apache-2.0

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, RwLock};

use qore_core::types::ForeignKey;

use super::types::{VirtualRelation, VirtualRelationsConfig};

/// In-memory store for virtual relations, with JSON persistence per connection.
pub struct VirtualRelationStore {
    data_dir: PathBuf,
    cache: RwLock<HashMap<String, VirtualRelationsConfig>>,
    /// Held from the reading of a file to its writing.
    writing: Mutex<()>,
}

impl VirtualRelationStore {
    pub fn new(data_dir: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&data_dir);
        Self {
            data_dir,
            cache: RwLock::new(HashMap::new()),
            writing: Mutex::new(()),
        }
    }

    fn file_path(&self, connection_id: &str) -> PathBuf {
        self.data_dir.join(format!("{}.json", connection_id))
    }

    /// What is known of the relations, for the readers.
    fn ensure_loaded(&self, connection_id: &str) -> VirtualRelationsConfig {
        self.load(connection_id).unwrap_or_else(|error| {
            tracing::warn!("{error}");
            VirtualRelationsConfig::default()
        })
    }

    /// A file that cannot be read is an error: taken for an empty one, the next
    /// change would replace it.
    fn load(&self, connection_id: &str) -> Result<VirtualRelationsConfig, String> {
        {
            let cache = self.cache.read().unwrap();
            if let Some(config) = cache.get(connection_id) {
                return Ok(config.clone());
            }
        }
        let path = self.file_path(connection_id);
        let unreadable = |reason: String| {
            format!(
                "The virtual relations in {} cannot be read: {reason}",
                path.display()
            )
        };
        let config = match std::fs::read_to_string(&path) {
            Ok(content) => {
                serde_json::from_str(&content).map_err(|error| unreadable(error.to_string()))?
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                VirtualRelationsConfig::default()
            }
            Err(error) => return Err(unreadable(error.to_string())),
        };
        let mut cache = self.cache.write().unwrap();
        cache.insert(connection_id.to_string(), config.clone());
        Ok(config)
    }

    fn save(&self, connection_id: &str, config: &VirtualRelationsConfig) -> Result<(), String> {
        let path = self.file_path(connection_id);
        let content = serde_json::to_string_pretty(config)
            .map_err(|e| format!("Failed to serialize virtual relations: {}", e))?;
        crate::paths::atomic_write(&path, content.as_bytes())
            .map_err(|e| format!("Failed to write virtual relations: {}", e))?;
        let mut cache = self.cache.write().unwrap();
        cache.insert(connection_id.to_string(), config.clone());
        Ok(())
    }

    pub fn list(&self, connection_id: &str) -> Vec<VirtualRelation> {
        self.ensure_loaded(connection_id).relations
    }

    /// Get virtual FKs for a specific table, returned as ForeignKey structs with is_virtual=true
    pub fn get_foreign_keys_for_table(
        &self,
        connection_id: &str,
        database: &str,
        schema: Option<&str>,
        table: &str,
    ) -> Vec<ForeignKey> {
        self.ensure_loaded(connection_id)
            .relations
            .iter()
            .filter(|r| {
                r.source_database == database
                    && r.source_schema.as_deref() == schema
                    && r.source_table == table
            })
            .map(|r| ForeignKey {
                column: r.source_column.clone(),
                referenced_table: r.referenced_table.clone(),
                referenced_column: r.referenced_column.clone(),
                referenced_schema: r.referenced_schema.clone(),
                referenced_database: r.referenced_database.clone(),
                constraint_name: r
                    .label
                    .clone()
                    .or_else(|| Some(format!("virtual_{}", r.id))),
                is_virtual: true,
                ..Default::default()
            })
            .collect()
    }

    pub fn add(&self, connection_id: &str, relation: VirtualRelation) -> Result<(), String> {
        let _writing = self.writing.lock().unwrap();
        let mut config = self.load(connection_id)?;
        config.relations.push(relation);
        self.save(connection_id, &config)
    }

    pub fn update(&self, connection_id: &str, relation: VirtualRelation) -> Result<(), String> {
        let _writing = self.writing.lock().unwrap();
        let mut config = self.load(connection_id)?;
        if let Some(pos) = config.relations.iter().position(|r| r.id == relation.id) {
            config.relations[pos] = relation;
            self.save(connection_id, &config)
        } else {
            Err("Virtual relation not found".to_string())
        }
    }

    pub fn delete(&self, connection_id: &str, relation_id: &str) -> Result<(), String> {
        let _writing = self.writing.lock().unwrap();
        let mut config = self.load(connection_id)?;
        let original_len = config.relations.len();
        config.relations.retain(|r| r.id != relation_id);
        if config.relations.len() == original_len {
            return Err("Virtual relation not found".to_string());
        }
        self.save(connection_id, &config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_cannot_be_read_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.json");
        let relation: VirtualRelation = serde_json::from_value(serde_json::json!({
            "id": "r", "source_database": "d", "source_table": "a", "source_column": "x",
            "referenced_table": "b", "referenced_column": "y"
        }))
        .unwrap();
        std::fs::write(&path, "{\"relations\": [").unwrap();
        let store = VirtualRelationStore::new(dir.path().to_path_buf());
        assert!(store.list("c").is_empty());
        assert!(store.add("c", relation.clone()).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"relations\": [");

        std::fs::remove_file(&path).unwrap();
        store.add("c", relation).unwrap();
        assert_eq!(store.list("c").len(), 1);
    }
}
