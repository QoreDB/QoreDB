// SPDX-License-Identifier: Apache-2.0

//! What is typed in the editor reaches MongoDB as it reads.

use super::*;
use qore_core::traits::StreamEvent;
use qore_core::types::QueryResult;

struct Shop {
    driver: Arc<MongoDriver>,
    session: SessionId,
    namespace: Namespace,
    collection: String,
}

impl Shop {
    async fn open(test: &str) -> EngineResult<Option<Self>> {
        let Some((driver, session, config)) =
            connect_or_skip(connect_mongo().await, Service::Mongo, test)?
        else {
            return Ok(None);
        };
        Ok(Some(Self {
            driver,
            session,
            namespace: Namespace::new(config.database.unwrap_or_else(|| "testdb".into())),
            collection: unique_name("commands"),
        }))
    }

    async fn run(&self, method: &str) -> EngineResult<QueryResult> {
        let query = format!("db.{}.{method}", self.collection);
        self.driver
            .execute_in_namespace(
                self.session,
                Some(self.namespace.clone()),
                &query,
                QueryId::new(),
            )
            .await
    }

    async fn documents(&self, method: &str) -> EngineResult<serde_json::Value> {
        let result = self.run(method).await?;
        Ok(result
            .rows
            .iter()
            .map(|row| row.values[0].to_json())
            .collect())
    }

    async fn close(self) -> EngineResult<()> {
        self.run("drop()").await?;
        self.driver.disconnect(self.session).await
    }
}

#[tokio::test]
async fn mongodb_runs_the_syntax_of_its_shell() -> EngineResult<()> {
    let Some(shop) = Shop::open("mongodb_shell").await? else {
        return Ok(());
    };
    let inserted = shop
        .run(
            "insertMany([{ _id: 1, age: 10, at: ISODate('2024-01-02') }, { _id: 2, age: 20 }, \
             { _id: 3, age: 30 }, { _id: 4, age: 40, name: 'Zoé' }])",
        )
        .await?;
    assert_eq!(inserted.affected_rows, Some(4));

    for (method, expected) in [
        (
            "find({ age: { $gt: 25 } }, { _id: 1 })",
            json!([{ "_id": 3 }, { "_id": 4 }]),
        ),
        (
            "find({}, { _id: 1 }).sort({ age: -1 }).skip(1).limit(2)",
            json!([{ "_id": 3 }, { "_id": 2 }]),
        ),
        (
            "findOne({ name: /^zO/i }, { age: 1 })",
            json!([{ "_id": 4, "age": 40 }]),
        ),
        (
            "find({ at: { $gte: ISODate('2024-01-01') } }, { _id: 1 })",
            json!([{ "_id": 1 }]),
        ),
        ("countDocuments({ age: { $lte: 20 } })", json!([2])),
        ("find({ age: { $lte: 20 } }).count()", json!([2])),
        ("distinct('age', { _id: { $in: [1, 2] } })", json!([10, 20])),
        (
            "aggregate([{ $match: { age: { $gt: 15 } } }, { $count: 'n' }])",
            json!([{ "n": 3 }]),
        ),
    ] {
        assert_eq!(shop.documents(method).await?, expected, "{method}");
    }

    for (method, affected) in [
        (
            "updateMany({ age: { $lt: 30 } }, { $set: { young: true } })",
            2,
        ),
        (
            "updateOne({ _id: 9 }, { $set: { age: 90 } }, { upsert: true })",
            1,
        ),
        ("replaceOne({ _id: 9 }, { age: 91 })", 1),
        ("deleteOne({ _id: 9 })", 1),
        ("deleteMany({ young: true })", 2),
    ] {
        assert_eq!(
            shop.run(method).await?.affected_rows,
            Some(affected),
            "{method}"
        );
    }
    assert_eq!(shop.documents("countDocuments()").await?, json!([2]));
    shop.run("createIndex({ age: 1 }, { name: 'by_age' })")
        .await?;
    assert_eq!(shop.run("getIndexes()").await?.rows.len(), 2);

    for method in [
        "remove({})",
        "find({}).explain()",
        "deleteMany()",
        "find({ a: b })",
    ] {
        assert!(shop.run(method).await.is_err(), "{method}");
    }
    assert_eq!(shop.documents("countDocuments()").await?, json!([2]));
    shop.close().await
}

#[tokio::test]
async fn mongodb_streams_what_the_command_returns() -> EngineResult<()> {
    let Some(shop) = Shop::open("mongodb_stream").await? else {
        return Ok(());
    };
    shop.run("insertMany([{ k: 'a' }, { k: 'a' }, { k: 'b' }])")
        .await?;
    for (method, expected) in [
        ("aggregate([{ $group: { _id: '$k' } }])", 2),
        ("find({}).limit(1)", 1),
        ("find()", 3),
    ] {
        let (sender, mut events) = tokio::sync::mpsc::channel(100);
        let query = format!("db.{}.{method}", shop.collection);
        shop.driver
            .execute_stream_in_namespace(
                shop.session,
                Some(shop.namespace.clone()),
                &query,
                QueryId::new(),
                sender,
            )
            .await?;
        let mut rows = 0;
        while let Some(event) = events.recv().await {
            if let StreamEvent::RowBatch(batch) = event {
                rows += batch.len();
            }
        }
        assert_eq!(rows, expected, "{method}");
    }
    shop.close().await
}

#[tokio::test]
async fn mongodb_edits_keep_the_types_of_a_document() -> EngineResult<()> {
    let Some(shop) = Shop::open("mongodb_types").await? else {
        return Ok(());
    };
    shop.run(
        "insertOne({ _id: 1, small: NumberInt(1), wide: NumberLong(2), real: Double(3), \
         digits: '0123456789abcdef01234567', owner: ObjectId('0123456789abcdef01234567'), \
         inner: { small: NumberInt(1), wide: NumberLong(2), list: [Double(1), Double(2)] } })",
    )
    .await?;
    let edited = RowData::new()
        .with_column("small", Value::Int(10))
        .with_column("wide", Value::Int(20))
        .with_column("real", Value::Int(30))
        .with_column("digits", Value::Text("aaaaaaaaaaaaaaaaaaaaaaaa".into()))
        .with_column("owner", Value::Text("bbbbbbbbbbbbbbbbbbbbbbbb".into()))
        .with_column(
            "inner",
            Value::Json(json!({ "small": 10, "wide": 20, "list": [1, 2, 3], "new": 4 })),
        );
    let key = RowData::new().with_column("_id", Value::Int(1));
    shop.driver
        .update_row(
            shop.session,
            &shop.namespace,
            &shop.collection,
            &key,
            &edited,
        )
        .await?;
    let types = shop
        .documents(
            "aggregate([{ $project: { _id: 0, t: [{ $type: '$small' }, { $type: '$wide' }, \
             { $type: '$real' }, { $type: '$digits' }, { $type: '$owner' }, \
             { $type: '$inner.small' }, { $type: '$inner.wide' }, \
             { $type: { $last: '$inner.list' } }, { $type: '$inner.new' }] } }])",
        )
        .await?;
    assert_eq!(
        types[0]["t"],
        json!([
            "int", "long", "double", "string", "objectId", "int", "long", "double", "int"
        ])
    );

    // What the document editor sends for a field taken out of the document.
    let mut removal = RowData::new();
    for name in ["small", "wide", "real", "digits", "owner"] {
        removal = removal.with_column(name, Value::Json(json!({ "$qoreRemoved": true })));
    }
    for (change, left) in [
        (
            removal.with_column("inner", Value::Int(1)),
            json!([{ "_id": 1, "inner": 1 }]),
        ),
        (
            RowData::new().with_column("inner", Value::Json(json!({ "$qoreRemoved": true }))),
            json!([{ "_id": 1 }]),
        ),
    ] {
        shop.driver
            .update_row(
                shop.session,
                &shop.namespace,
                &shop.collection,
                &key,
                &change,
            )
            .await?;
        assert_eq!(shop.documents("find({})").await?, left);
    }
    shop.close().await
}

#[tokio::test]
async fn mongodb_applies_every_filter() -> EngineResult<()> {
    use qore_core::types::{ColumnFilter, FilterOperator, TableQueryOptions};

    let Some(shop) = Shop::open("mongodb_filters").await? else {
        return Ok(());
    };
    shop.run(
        "insertMany([{ age: 5 }, { age: 15, id: '0123456789abcdef01234567' }, \
         { age: 25, id: ObjectId('0123456789abcdef01234567') }])",
    )
    .await?;
    let count = async |filters: Vec<(&str, FilterOperator, Value)>| {
        let options = TableQueryOptions {
            filters: Some(
                filters
                    .into_iter()
                    .map(|(column, operator, value)| ColumnFilter {
                        column: column.into(),
                        operator,
                        value,
                        options: Default::default(),
                    })
                    .collect(),
            ),
            ..Default::default()
        };
        shop.driver
            .query_table(shop.session, &shop.namespace, &shop.collection, options)
            .await
            .map(|page| page.result.rows.len())
    };
    let between = vec![
        ("age", FilterOperator::Gte, Value::Int(10)),
        ("age", FilterOperator::Lte, Value::Int(20)),
    ];
    assert_eq!(count(between).await?, 1);
    let id = Value::Text("0123456789abcdef01234567".into());
    assert_eq!(
        count(vec![("id", FilterOperator::Eq, id.clone())]).await?,
        2
    );
    assert_eq!(count(vec![("id", FilterOperator::Neq, id)]).await?, 1);
    shop.close().await
}
