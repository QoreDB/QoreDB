// SPDX-License-Identifier: BUSL-1.1

use super::*;

fn generated(before: &[Value], after: &[Value]) -> GeneratedMigration {
    generated_for("postgres", before, after)
}

fn generated_for(driver: &str, before: &[Value], after: &[Value]) -> GeneratedMigration {
    generate_migration(&snapshot(driver, before), &snapshot(driver, after)).unwrap()
}

/// The statements that run, one line each.
fn statements(script: &str) -> Vec<&str> {
    script
        .lines()
        .filter(|line| {
            line.starts_with("CREATE") || line.starts_with("ALTER") || line.starts_with("DROP")
        })
        .collect()
}

#[test]
fn the_same_schema_needs_no_migration() {
    let users = [table("users", &[id()])];
    let migration = generated(&users, &users);
    assert!(migration.is_empty);
    assert_eq!(migration.up, "");
}

#[test]
fn an_added_column_goes_away_again() {
    let migration = generated(
        &[table("users", &[id()])],
        &[table("users", &[id(), column("email", "text")])],
    );
    assert_eq!(
        migration.up,
        "ALTER TABLE \"public\".\"users\" ADD COLUMN \"email\" text;"
    );
    assert_eq!(
        migration.down,
        "ALTER TABLE \"public\".\"users\" DROP COLUMN \"email\";"
    );
    assert!(!migration.has_irreversible);
}

#[test]
fn a_dropped_column_does_not_come_back_by_itself() {
    let index = json!({ "indexes": [{ "name": "by_email", "columns": ["email"] }] });
    let migration = generated(
        &[with(
            table(
                "users",
                &[id(), column("email", "text"), column("age", "integer")],
            ),
            index,
        )],
        &[table("users", &[id(), column("age", "bigint")])],
    );
    assert!(migration.has_irreversible);
    // Its index cannot run without it either.
    assert_eq!(
        statements(&migration.down),
        [
            "ALTER TABLE \"public\".\"users\" ALTER COLUMN \"age\" TYPE integer USING \"age\"::integer;"
        ]
    );
    assert!(
        migration
            .down
            .contains("-- ALTER TABLE \"public\".\"users\" ADD COLUMN \"email\" text;")
    );
    assert!(migration.down.contains("-- CREATE INDEX \"by_email\""));
    assert!(migration.down.contains("IRREVERSIBLE"));
}

#[test]
fn a_key_is_not_dropped_for_one_that_cannot_come_back() {
    let part = |name: &str| {
        with(
            column(name, "integer"),
            json!({ "nullable": false, "isPrimaryKey": true }),
        )
    };
    let named = json!({ "primaryKeyName": "users_key" });
    let migration = generated(
        &[with(table("users", &[part("a"), part("b")]), named.clone())],
        &[with(table("users", &[part("a")]), named)],
    );
    assert_eq!(statements(&migration.down), Vec::<&str>::new());
    assert!(
        migration
            .down
            .contains("-- ALTER TABLE \"public\".\"users\" DROP CONSTRAINT")
    );
}

#[test]
fn tables_are_created_and_dropped_in_the_order_of_their_keys() {
    let orders = with(
        table("a_orders", &[id(), column("user_id", "integer")]),
        json!({ "foreignKeys": [points_to("fk", "user_id", "z_users")] }),
    );
    let users = table("z_users", &[id()]);
    let migration = generated(&[], &[orders, users]);
    assert_eq!(
        statements(&migration.up),
        [
            "CREATE TABLE \"public\".\"z_users\" (",
            "CREATE TABLE \"public\".\"a_orders\" (",
        ]
    );
    assert_eq!(
        statements(&migration.down),
        [
            "DROP TABLE \"public\".\"a_orders\";",
            "DROP TABLE \"public\".\"z_users\";",
        ]
    );
}

#[test]
fn tables_that_point_to_each_other_get_their_keys_afterwards() {
    let member = |name: &str, other: &str| {
        with(
            table(name, &[id(), column("other", "integer")]),
            json!({ "foreignKeys": [points_to(&format!("{name}_fk"), "other", other)] }),
        )
    };
    let migration = generated(&[], &[member("left", "right"), member("right", "left")]);
    assert_eq!(
        statements(&migration.up),
        [
            "CREATE TABLE \"public\".\"left\" (",
            "CREATE TABLE \"public\".\"right\" (",
            "ALTER TABLE \"public\".\"left\" ADD CONSTRAINT \"left_fk\" FOREIGN KEY (\"other\") \
             REFERENCES \"public\".\"right\" (\"id\");",
        ]
    );
    assert_eq!(
        statements(&migration.down),
        [
            "ALTER TABLE \"public\".\"left\" DROP CONSTRAINT \"left_fk\";",
            "DROP TABLE \"public\".\"right\";",
            "DROP TABLE \"public\".\"left\";",
        ]
    );
}

#[test]
fn a_key_leaves_before_its_target_and_arrives_after_it() {
    let orders = |target: &str| {
        with(
            table("orders", &[id(), column("owner", "integer")]),
            json!({ "foreignKeys": [points_to("owner_fk", "owner", target)] }),
        )
    };
    let migration = generated(
        &[orders("people"), table("people", &[id()])],
        &[orders("users"), table("users", &[id()])],
    );
    let key = "ALTER TABLE \"public\".\"orders\" ADD CONSTRAINT \"owner_fk\" FOREIGN KEY (\"owner\") \
               REFERENCES \"public\".\"users\" (\"id\");";
    assert_eq!(
        statements(&migration.up),
        [
            "ALTER TABLE \"public\".\"orders\" DROP CONSTRAINT \"owner_fk\";",
            "DROP TABLE \"public\".\"people\";",
            "CREATE TABLE \"public\".\"users\" (",
            key,
        ]
    );
}

#[test]
fn what_the_engine_cannot_do_is_told_and_not_passed_over() {
    let migration = generated_for(
        "sqlite",
        &[table("users", &[column("n", "integer")])],
        &[table(
            "users",
            &[column("n", "text"), column("email", "text")],
        )],
    );
    assert!(!migration.is_empty);
    assert!(migration.up.contains("ADD COLUMN"));
    assert_eq!(migration.unexpressed, ["n"]);
    assert!(
        migration
            .down
            .contains("-- Not reverted, this database cannot do it in place: n")
    );
    assert_eq!(migration.warnings[0].code, "sqlite.alterColumnUnsupported");
}

#[test]
fn the_name_of_the_captured_database_is_not_written() {
    let mut users = table("users", &[id()]);
    users["namespace"] = json!({ "database": "shop" });
    let migration = generated_for("mysql", &[], &[users]);
    assert!(migration.up.starts_with("CREATE TABLE `users` ("));
    assert_eq!(migration.down, "DROP TABLE `users`;");
}

#[test]
fn what_is_not_described_is_reported() {
    let users = with(
        table("users", &[id()]),
        json!({ "gaps": [{ "kind": "trigger", "name": "audit" }] }),
    );
    let migration = generated(&[], &[users]);
    let warning = &migration.warnings[0];
    assert_eq!(warning.code, "schema.notWritten");
    assert_eq!(warning.params["objects"], "TRIGGER audit");
}

#[test]
fn an_older_baseline_is_not_taken_for_a_change() {
    let old = legacy(snapshot(
        "postgres",
        &[table("users", &[id(), column("name", "character varying")])],
    ));
    let current = snapshot(
        "postgres",
        &[table(
            "users",
            &[id(), column("name", "character varying(80)")],
        )],
    );
    assert!(generate_migration(&old, &current).unwrap().is_empty);
}
