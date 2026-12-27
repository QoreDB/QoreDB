// SPDX-License-Identifier: Apache-2.0

use qore_core::types::{ForeignKey, TableColumn, TableIndex, TableSchema};

use super::*;

fn column(name: &str) -> ColumnDef {
    ColumnDef {
        name: name.into(),
        data_type: "integer".into(),
        nullable: true,
        ..Default::default()
    }
}

fn key(name: &str) -> ColumnDef {
    ColumnDef {
        is_primary_key: true,
        nullable: false,
        ..column(name)
    }
}

fn typed(name: &str, data_type: &str) -> ColumnDef {
    ColumnDef {
        data_type: data_type.into(),
        ..column(name)
    }
}

fn table(columns: Vec<ColumnDef>) -> TableDefinition {
    TableDefinition {
        namespace: Namespace {
            database: "app".into(),
            schema: Some("public".into()),
        },
        table_name: "users".into(),
        columns,
        ..Default::default()
    }
}

fn index(name: &str, columns: &[&str]) -> IndexDef {
    IndexDef {
        name: name.into(),
        columns: columns.iter().map(|name| name.to_string()).collect(),
        ..Default::default()
    }
}

fn reference(name: &str, column: &str, table: &str) -> ForeignKeyDef {
    ForeignKeyDef {
        name: Some(name.into()),
        columns: vec![column.into()],
        ref_table: table.into(),
        ref_columns: vec!["id".into()],
        ..Default::default()
    }
}

fn alter(before: &TableDefinition, after: &TableDefinition, dialect: DdlDialect) -> DdlScript {
    let ops = diff_tables(before, after, dialect, &Renames::default());
    alter_table(after, &ops, dialect)
}

fn kinds(before: &TableDefinition, after: &TableDefinition) -> Vec<String> {
    diff_tables(before, after, DdlDialect::Postgres, &Renames::default())
        .iter()
        .map(|op| {
            serde_json::to_value(op).unwrap()["kind"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect()
}

fn codes(script: &DdlScript) -> Vec<&str> {
    script.warnings.iter().map(|w| w.code.as_str()).collect()
}

const DIALECTS: [DdlDialect; 9] = [
    DdlDialect::Postgres,
    DdlDialect::Cockroach,
    DdlDialect::MySql,
    DdlDialect::MariaDb,
    DdlDialect::SingleStore,
    DdlDialect::Sqlite,
    DdlDialect::DuckDb,
    DdlDialect::SqlServer,
    DdlDialect::ClickHouse,
];

#[test]
fn creates_a_table_with_all_it_declares() {
    let mut definition = table(vec![
        ColumnDef {
            identity: Some("ALWAYS".into()),
            is_auto_increment: true,
            ..key("id")
        },
        ColumnDef {
            default_value: Some("'it''s'".into()),
            comment: Some("l'e-mail".into()),
            length: Some(50),
            nullable: false,
            ..typed("email", "varchar")
        },
        ColumnDef {
            precision: Some(10),
            scale: Some(2),
            ..typed("price", "numeric")
        },
        ColumnDef {
            generated: Some(GeneratedColumn {
                expression: "price * 2".into(),
                stored: true,
            }),
            ..typed("total", "numeric")
        },
        ColumnDef {
            collation: Some("\"C\"".into()),
            ..typed("code", "text")
        },
    ]);
    definition.comment = Some("people".into());
    definition.indexes = vec![
        IndexDef {
            unique: true,
            is_constraint: true,
            ..index("users_code_key", &["code"])
        },
        IndexDef {
            predicate: Some("price > 0".into()),
            method: Some("btree".into()),
            ..index("part", &["price"])
        },
        IndexDef {
            method: Some("gin".into()),
            ..index("words", &["code"])
        },
        IndexDef {
            body: Some("USING btree (lower(code))".into()),
            ..index("low", &["lower(code)"])
        },
    ];
    definition.checks = vec![CheckConstraint {
        name: Some("positive".into()),
        expression: "price > 0".into(),
    }];
    definition.foreign_keys = vec![ForeignKeyDef {
        columns: vec!["code".into(), "email".into()],
        ref_columns: vec!["a".into(), "b".into()],
        ref_schema: Some("other".into()),
        on_delete: Some("CASCADE".into()),
        ..reference("fk", "", "codes")
    }];

    let script = create_table(&definition, DdlDialect::Postgres);
    assert_eq!(
        script.statements,
        [
            r#"CREATE TABLE "public"."users" (
  "id" integer GENERATED ALWAYS AS IDENTITY NOT NULL PRIMARY KEY,
  "email" varchar(50) NOT NULL DEFAULT 'it''s',
  "price" numeric(10, 2),
  "total" numeric GENERATED ALWAYS AS (price * 2) STORED,
  "code" text COLLATE "C",
  CONSTRAINT "users_code_key" UNIQUE ("code"),
  CONSTRAINT "positive" CHECK (price > 0),
  CONSTRAINT "fk" FOREIGN KEY ("code", "email") REFERENCES "other"."codes" ("a", "b") ON DELETE CASCADE
);"#,
            r#"COMMENT ON TABLE "public"."users" IS 'people';"#,
            r#"COMMENT ON COLUMN "public"."users"."email" IS 'l''e-mail';"#,
            r#"CREATE INDEX "part" ON "public"."users" ("price") WHERE price > 0;"#,
            r#"CREATE INDEX "words" ON "public"."users" USING gin ("code");"#,
            r#"CREATE INDEX "low" ON "public"."users" USING btree (lower(code));"#,
        ]
    );
    assert_eq!(script.warnings, []);
}

#[test]
fn mysql_declares_its_indexes_with_the_table() {
    // Afterwards, the server has already made one of that name for the key.
    let mut definition = table(vec![
        ColumnDef {
            is_auto_increment: true,
            ..key("id")
        },
        typed("bio", "text"),
        typed("at", "timestamp"),
    ]);
    definition.indexes = vec![
        index("fk", &["id"]),
        IndexDef {
            method: Some("fulltext".into()),
            ..index("words", &["bio"])
        },
    ];
    definition.foreign_keys = vec![reference("fk", "id", "accounts")];
    assert_eq!(
        create_table(&definition, DdlDialect::MySql).statements,
        ["CREATE TABLE `app`.`users` (
  `id` integer NOT NULL PRIMARY KEY AUTO_INCREMENT,
  `bio` text,
  `at` timestamp NULL,
  KEY `fk` (`id`),
  FULLTEXT KEY `words` (`bio`),
  CONSTRAINT `fk` FOREIGN KEY (`id`) REFERENCES `app`.`accounts` (`id`)
);"]
    );
}

#[test]
fn a_composite_key_keeps_its_order() {
    let mut definition = table(vec![key("a"), key("b"), column("c")]);
    definition.primary_key = vec!["b".into(), "a".into()];
    let sql = &create_table(&definition, DdlDialect::Sqlite).statements[0];
    assert!(sql.contains("PRIMARY KEY (\"b\", \"a\")"), "{sql}");

    // A form unticks one column and ticks another.
    definition.columns = vec![key("a"), column("b"), key("c")];
    assert_eq!(definition.key_columns(), ["a", "c"]);
}

#[test]
fn a_serial_column_brings_its_sequence_along() {
    let with_default = |default: &str| {
        let id = ColumnDef {
            default_value: Some(default.into()),
            is_auto_increment: true,
            ..key("id")
        };
        create_table(&table(vec![id]), DdlDialect::Postgres)
    };
    let own = with_default("nextval('public.users_id_seq'::regclass)");
    assert!(own.statements[0].contains("\"id\" serial NOT NULL"));
    assert_eq!(codes(&own), Vec::<&str>::new());

    let shared = with_default("nextval('ids'::regclass)");
    assert!(shared.statements[0].contains("DEFAULT nextval('ids'::regclass)"));
    assert_eq!(codes(&shared), ["sequence.referenced"]);
}

#[test]
fn sqlite_wants_parentheses_around_a_computed_default() {
    for (default, written) in [
        ("'it''s'", "'it''s'"),
        ("-1.5", "-1.5"),
        ("x'00'", "x'00'"),
        ("current_timestamp", "current_timestamp"),
        ("datetime('now')", "(datetime('now'))"),
        ("'a' || 'b'", "('a' || 'b')"),
        ("(1 + 2)", "(1 + 2)"),
    ] {
        let column = ColumnDef {
            default_value: Some(default.into()),
            ..column("a")
        };
        let sql = &create_table(&table(vec![column]), DdlDialect::Sqlite).statements[0];
        assert!(sql.contains(&format!("DEFAULT {written}\n")), "{sql}");
    }
}

#[test]
fn what_an_engine_lacks_is_reported() {
    let mut definition = table(vec![ColumnDef {
        comment: Some("note".into()),
        ..key("id")
    }]);
    definition.comment = Some("note".into());
    assert_eq!(
        codes(&create_table(&definition, DdlDialect::Sqlite)),
        ["comments.columnUnsupported", "comments.tableUnsupported"]
    );
    definition.indexes = vec![IndexDef {
        unique: true,
        predicate: Some("id > 1".into()),
        ..index("i", &["id"])
    }];
    definition.foreign_keys = vec![reference("fk", "id", "t")];
    definition.checks = vec![CheckConstraint {
        name: None,
        expression: "id > 1".into(),
    }];
    assert_eq!(
        codes(&create_table(&definition, DdlDialect::SingleStore)),
        [
            "indexes.uniqueDowngraded",
            "indexes.partialUnsupported",
            "check.unsupported",
            "fk.unsupported"
        ]
    );
}

#[test]
fn identical_tables_have_no_difference() {
    let mut definition = table(vec![key("id"), column("a")]);
    definition.indexes = vec![index("i", &["a"])];
    definition.foreign_keys = vec![reference("fk", "a", "t")];
    for dialect in DIALECTS {
        let ops = diff_tables(&definition, &definition, dialect, &Renames::default());
        assert_eq!(ops, []);
    }
}

#[test]
fn a_changed_key_is_dropped_by_name_then_added() {
    let mut before = table(vec![key("id"), column("email")]);
    before.primary_key_name = Some("users_pkey".into());
    let after = table(vec![column("id"), key("email")]);
    let primary = |before: &TableDefinition, dialect| -> Vec<String> {
        alter(before, &after, dialect)
            .statements
            .into_iter()
            .filter(|sql| sql.contains("PRIMARY KEY") || sql.contains("DROP CONSTRAINT"))
            .collect()
    };
    assert_eq!(
        primary(&before, DdlDialect::Postgres),
        [
            r#"ALTER TABLE "public"."users" DROP CONSTRAINT "users_pkey";"#,
            r#"ALTER TABLE "public"."users" ADD PRIMARY KEY ("email");"#
        ]
    );
    assert_eq!(
        primary(&before, DdlDialect::MySql),
        [
            "ALTER TABLE `app`.`users` DROP PRIMARY KEY;",
            "ALTER TABLE `app`.`users` ADD PRIMARY KEY (`email`);"
        ]
    );
    assert!(
        primary(&before, DdlDialect::SqlServer)[1]
            .contains("ADD CONSTRAINT [PK_users] PRIMARY KEY ([email])")
    );
    let sqlite = alter(&before, &after, DdlDialect::Sqlite);
    assert!(codes(&sqlite).contains(&"pk.alterUnsupported"));
    assert!(sqlite.unexpressed.contains(&"PRIMARY KEY (id)".to_string()));

    before.primary_key_name = None;
    let unnamed = alter(&before, &after, DdlDialect::Postgres);
    assert!(codes(&unnamed).contains(&"pk.dropRequiresName"));
}

#[test]
fn a_changed_object_of_the_same_name_is_replaced() {
    let mut before = table(vec![key("id"), column("a")]);
    before.indexes = vec![index("i", &["a"])];
    before.checks = vec![CheckConstraint {
        name: Some("c".into()),
        expression: "a > 1".into(),
    }];
    before.foreign_keys = vec![reference("fk", "a", "t")];

    let changed: [fn(&mut TableDefinition); 7] = [
        |t| t.indexes[0].columns.push("id".into()),
        |t| t.indexes[0].unique = true,
        |t| t.indexes[0].method = Some("hash".into()),
        |t| t.indexes[0].predicate = Some("a > 1".into()),
        |t| t.checks[0].expression = "a > 2".into(),
        |t| t.foreign_keys[0].ref_table = "other".into(),
        |t| t.foreign_keys[0].on_delete = Some("CASCADE".into()),
    ];
    for change in changed {
        let mut after = before.clone();
        change(&mut after);
        let kinds = kinds(&before, &after);
        assert!(kinds[0].starts_with("drop_"), "{kinds:?}");
        assert!(kinds[1].starts_with("add_"), "{kinds:?}");
        assert_eq!(kinds.len(), 2);
    }

    // Defaults that are written or not, and a schema that is said or not.
    let mut same = before.clone();
    same.indexes[0].method = Some("btree".into());
    same.foreign_keys[0].ref_schema = Some("public".into());
    same.foreign_keys[0].on_update = Some("NO ACTION".into());
    assert_eq!(kinds(&before, &same), Vec::<String>::new());
}

#[test]
fn changes_come_in_an_order_that_runs() {
    let mut before = table(vec![key("id"), column("old")]);
    before.primary_key_name = Some("users_pkey".into());
    before.indexes = vec![index("i", &["old"])];
    before.foreign_keys = vec![reference("fk", "old", "t")];
    let mut after = table(vec![column("id"), key("new")]);
    after.indexes = vec![IndexDef {
        unique: true,
        is_constraint: true,
        ..index("i", &["new"])
    }];
    after.foreign_keys = vec![reference("fk", "id", "users")];
    after.table_name = "people".into();
    after.comment = Some("people".into());
    assert_eq!(
        kinds(&before, &after),
        [
            "drop_foreign_key",
            "drop_index",
            "drop_primary_key",
            "drop_column",
            "alter_column",
            "add_column",
            "add_primary_key",
            "add_index",
            "add_foreign_key",
            "set_table_comment",
            "rename_table"
        ]
    );
}

#[test]
fn a_renamed_column_keeps_what_covers_it() {
    let mut before = table(vec![key("mail"), column("b")]);
    before.indexes = vec![index("i", &["b", "mail"])];
    let mut after = table(vec![
        ColumnDef {
            data_type: "text".into(),
            ..key("email")
        },
        column("b"),
    ]);
    let renames = Renames {
        columns: vec![("mail".into(), "email".into())],
    };
    // The form may still show the old name.
    for covered in ["mail", "email"] {
        after.indexes = vec![index("i", &["b", covered])];
        let ops = diff_tables(&before, &after, DdlDialect::Postgres, &renames);
        assert_eq!(
            alter_table(&after, &ops, DdlDialect::Postgres).statements,
            [
                r#"ALTER TABLE "public"."users" RENAME COLUMN "mail" TO "email";"#,
                r#"ALTER TABLE "public"."users" ALTER COLUMN "email" TYPE text USING "email"::text;"#
            ]
        );
    }
}

#[test]
fn a_name_freed_by_a_rename_can_be_used_again() {
    let rename = |from: &str, to: &str| Renames {
        columns: vec![(from.into(), to.into())],
    };
    let kinds = |before: &[&str], after: &[&str], renames: &Renames| {
        let of = |names: &[&str]| table(names.iter().map(|name| column(name)).collect());
        diff_tables(&of(before), &of(after), DdlDialect::Postgres, renames)
    };
    let reused = kinds(&["a"], &["b", "a"], &rename("a", "b"));
    assert!(matches!(
        &reused[..],
        [AlterOp::RenameColumn { to, .. }, AlterOp::AddColumn { column }]
            if to == "b" && column.name == "a"
    ));
    let taken = kinds(&["a", "b"], &["b"], &rename("a", "b"));
    assert!(matches!(
        &taken[..],
        [AlterOp::DropColumn { column }, AlterOp::RenameColumn { from, .. }]
            if column.name == "b" && from == "a"
    ));
}

#[test]
fn a_shorter_type_never_truncates() {
    let using = |data_type: &str| {
        let before = table(vec![typed("m", "text")]);
        let after = table(vec![typed("m", data_type)]);
        let script = alter(&before, &after, DdlDialect::Postgres);
        script.statements[0]
            .split_once(" USING ")
            .map(|(_, cast)| cast.to_string())
            .unwrap()
    };
    assert_eq!(using("character varying(5)"), r#""m"::varchar;"#);
    assert_eq!(using("char(5)"), r#""m"::varchar;"#);
    assert_eq!(using("varchar(5)[]"), r#""m"::varchar[];"#);
    assert_eq!(using("bit(5)"), r#""m"::varbit;"#);
    assert_eq!(using("numeric(5, 1)"), r#""m"::numeric(5, 1);"#);
}

#[test]
fn a_renamed_key_column_keeps_its_rank() {
    let mut before = table(vec![key("a"), key("b")]);
    before.primary_key = vec!["b".into(), "a".into()];
    let mut after = before.clone();
    after.columns[1].name = "c".into();
    let renames = Renames {
        columns: vec![("b".into(), "c".into())],
    };
    let ops = diff_tables(&before, &after, DdlDialect::Postgres, &renames);
    assert_eq!(ops.len(), 1, "{ops:?}");
}

#[test]
fn a_computed_column_that_changes_is_replaced_with_its_index() {
    let computed = |expression: &str| ColumnDef {
        generated: Some(GeneratedColumn {
            expression: expression.into(),
            stored: true,
        }),
        ..column("total")
    };
    let mut before = table(vec![key("id"), computed("id * 2")]);
    before.indexes = vec![index("i", &["total"]), index("j", &["id"])];
    let mut after = before.clone();
    after.columns[1] = computed("id * 3");
    assert_eq!(
        kinds(&before, &after),
        ["drop_index", "drop_column", "add_column", "add_index"]
    );
}

#[test]
fn postgres_changes_a_column_one_property_at_a_time() {
    let before = table(vec![ColumnDef {
        default_value: Some("'a'::text".into()),
        ..typed("m", "text")
    }]);
    let after = table(vec![ColumnDef {
        default_value: Some("'a'::mood".into()),
        nullable: false,
        comment: Some("note".into()),
        ..typed("m", "mood")
    }]);
    assert_eq!(
        alter(&before, &after, DdlDialect::Postgres).statements,
        [
            r#"ALTER TABLE "public"."users" ALTER COLUMN "m" DROP DEFAULT;"#,
            r#"ALTER TABLE "public"."users" ALTER COLUMN "m" TYPE mood USING "m"::mood;"#,
            r#"ALTER TABLE "public"."users" ALTER COLUMN "m" SET DEFAULT 'a'::mood;"#,
            r#"ALTER TABLE "public"."users" ALTER COLUMN "m" SET NOT NULL;"#,
            r#"COMMENT ON COLUMN "public"."users"."m" IS 'note';"#,
        ]
    );
    let longer = |length: &str| table(vec![typed("m", length)]);
    assert_eq!(
        alter(
            &longer("varchar(10)"),
            &longer("varchar(20)"),
            DdlDialect::Postgres
        )
        .statements,
        [r#"ALTER TABLE "public"."users" ALTER COLUMN "m" TYPE varchar(20);"#]
    );
}

#[test]
fn mysql_restates_a_column_once_with_all_its_changes() {
    let before = table(vec![ColumnDef {
        comment: Some("kept".into()),
        ..typed("a", "int")
    }]);
    let mut after = before.clone();
    after.columns[0].data_type = "bigint".into();
    after.columns[0].nullable = false;
    assert_eq!(
        alter(&before, &after, DdlDialect::MySql).statements,
        ["ALTER TABLE `app`.`users` MODIFY COLUMN `a` bigint NOT NULL COMMENT 'kept';"]
    );

    let mut after = before.clone();
    after.columns[0].default_value = Some("3".into());
    assert_eq!(
        alter(&before, &after, DdlDialect::MySql).statements,
        ["ALTER TABLE `app`.`users` ALTER COLUMN `a` SET DEFAULT 3;"]
    );

    let width = |data_type: &str| table(vec![typed("a", data_type)]);
    let same = |a: &str, b: &str| {
        diff_tables(&width(a), &width(b), DdlDialect::MySql, &Renames::default()).is_empty()
    };
    assert!(same("int(11) unsigned", "int unsigned"));
    assert!(!same("tinyint(1)", "tinyint"));
    assert!(!same("enum('a')", "enum('A')"));
    assert!(!same("decimal(10,2)", "decimal(10,3)"));
}

#[test]
fn mysql_adds_an_auto_increment_column_with_its_key() {
    let before = table(vec![column("a")]);
    let after = table(vec![
        column("a"),
        ColumnDef {
            is_auto_increment: true,
            ..key("id")
        },
    ]);
    assert_eq!(
        alter(&before, &after, DdlDialect::MySql).statements,
        ["ALTER TABLE `app`.`users` ADD COLUMN `id` integer NOT NULL PRIMARY KEY AUTO_INCREMENT;"]
    );
}

#[test]
fn sql_server_sets_a_default_aside_to_change_its_column() {
    let before = table(vec![ColumnDef {
        default_value: Some("((1))".into()),
        comment: Some("old".into()),
        ..typed("a", "int")
    }]);
    let mut after = before.clone();
    after.columns[0].data_type = "bigint".into();
    after.columns[0].comment = Some("it's".into());
    after.comment = Some("t".into());
    let script = alter(&before, &after, DdlDialect::SqlServer);
    assert_eq!(
        script.statements,
        [
            "DECLARE @drop_default nvarchar(max) = (SELECT N'ALTER TABLE [public].[users] \
             DROP CONSTRAINT ' + QUOTENAME(name) FROM sys.default_constraints \
             WHERE parent_object_id = OBJECT_ID(N'[public].[users]') \
             AND COL_NAME(parent_object_id, parent_column_id) = N'a') EXEC (@drop_default);",
            "ALTER TABLE [public].[users] ALTER COLUMN [a] bigint NULL;",
            "ALTER TABLE [public].[users] ADD DEFAULT ((1)) FOR [a];",
            "EXEC sys.sp_updateextendedproperty N'MS_Description', N'it''s', \
             N'SCHEMA', N'public', N'TABLE', N'users', N'COLUMN', N'a';",
            "EXEC sys.sp_addextendedproperty N'MS_Description', N't', \
             N'SCHEMA', N'public', N'TABLE', N'users';",
        ]
    );
    assert_eq!(script.unexpressed, Vec::<String>::new());

    after.columns[0].is_auto_increment = true;
    let script = alter(&before, &after, DdlDialect::SqlServer);
    assert_eq!(script.unexpressed, ["a"]);
}

#[test]
fn a_name_the_server_made_up_identifies_nothing() {
    let with_name = |unique: &str, check: &str| {
        let mut definition = table(vec![column("a")]);
        definition.indexes = vec![IndexDef {
            unique: true,
            is_constraint: true,
            ..index(unique, &["a"])
        }];
        definition.checks = vec![CheckConstraint {
            name: Some(check.into()),
            expression: "a > 0".into(),
        }];
        definition
    };
    let here = with_name("UQ__users__3BD0198E5F1C1E2A", "CK__users__a__4AB81AF0");
    let there = with_name("UQ__users__0000198E5F1C1E2A", "CK__users__a__00B81AF0");
    let server = DdlDialect::SqlServer;
    assert_eq!(alter(&here, &there, server), DdlScript::default());
    let created = &create_table(&here, server).statements[0];
    assert!(!created.contains("CONSTRAINT"), "{created}");

    let dropped = alter(&here, &table(vec![column("a")]), server);
    assert_eq!(codes(&dropped), ["constraint.generatedName"; 2]);
}

#[test]
fn an_index_is_dropped_the_way_it_was_made() {
    let mut before = table(vec![column("a")]);
    before.indexes = vec![index("i", &["a"])];
    let after = table(vec![column("a")]);
    let mut dropped = |dialect, is_constraint| {
        before.indexes[0].is_constraint = is_constraint;
        before.indexes[0].unique = is_constraint;
        alter(&before, &after, dialect).statements.join("")
    };
    for (dialect, plain, constraint) in [
        (
            DdlDialect::Postgres,
            r#"DROP INDEX "public"."i";"#,
            r#"ALTER TABLE "public"."users" DROP CONSTRAINT "i";"#,
        ),
        (
            DdlDialect::Cockroach,
            r#"DROP INDEX "public"."users"@"i";"#,
            r#"DROP INDEX "public"."users"@"i" CASCADE;"#,
        ),
        (
            DdlDialect::SqlServer,
            "DROP INDEX [i] ON [public].[users];",
            "ALTER TABLE [public].[users] DROP CONSTRAINT [i];",
        ),
        (DdlDialect::Sqlite, r#"DROP INDEX "i";"#, ""),
        (DdlDialect::DuckDb, r#"DROP INDEX "public"."i";"#, ""),
    ] {
        assert_eq!(dropped(dialect, false), plain);
        assert_eq!(dropped(dialect, true), constraint);
    }
    assert_eq!(
        dropped(DdlDialect::MySql, false),
        "DROP INDEX `i` ON `app`.`users`;"
    );
}

#[test]
fn a_unique_box_ticked_on_an_existing_column_adds_a_constraint() {
    let before = table(vec![column("a")]);
    let mut after = before.clone();
    after.columns[0].is_unique = true;
    let mut covered = after.clone();
    covered.indexes = vec![IndexDef {
        unique: true,
        is_constraint: true,
        ..index("i", &["a"])
    }];
    let mut unticked = covered.clone();
    unticked.columns[0].is_unique = false;
    assert_eq!(kinds(&unticked, &covered), Vec::<String>::new());
    assert_eq!(
        alter(&before, &after, DdlDialect::Postgres).statements,
        [r#"ALTER TABLE "public"."users" ADD CONSTRAINT "users_a_key" UNIQUE ("a");"#]
    );
}

#[test]
fn sqlite_takes_a_foreign_key_only_with_its_column() {
    let before = table(vec![key("id")]);
    let mut after = table(vec![key("id"), column("owner")]);
    after.foreign_keys = vec![reference("fk", "owner", "accounts")];
    let script = alter(&before, &after, DdlDialect::Sqlite);
    assert_eq!(
        script.statements,
        [r#"ALTER TABLE "users" ADD COLUMN "owner" integer REFERENCES "accounts" ("id");"#]
    );
    assert_eq!(script.unexpressed, Vec::<String>::new());

    let script = alter(&after, &before, DdlDialect::Sqlite);
    assert_eq!(script.unexpressed, ["fk"]);
}

#[test]
fn duckdb_adds_constraints_after_the_column() {
    let before = table(vec![key("id")]);
    let mut after = table(vec![
        key("id"),
        ColumnDef {
            nullable: false,
            default_value: Some("1".into()),
            ..column("n")
        },
    ]);
    after.checks = vec![CheckConstraint {
        name: None,
        expression: "n > 0".into(),
    }];
    let script = alter(&before, &after, DdlDialect::DuckDb);
    assert_eq!(
        script.statements,
        [
            r#"ALTER TABLE "public"."users" ADD COLUMN "n" integer DEFAULT 1;"#,
            r#"ALTER TABLE "public"."users" ALTER COLUMN "n" SET NOT NULL;"#
        ]
    );
    assert_eq!(script.unexpressed, ["n > 0"]);
}

#[test]
fn every_change_is_either_written_or_reported() {
    let mut full = table(vec![
        ColumnDef {
            comment: Some("c".into()),
            default_value: Some("1".into()),
            ..typed("a", "bigint")
        },
        key("b"),
        ColumnDef {
            generated: Some(GeneratedColumn {
                expression: "a + 1".into(),
                stored: false,
            }),
            ..column("g")
        },
    ]);
    full.primary_key_name = Some("pk".into());
    full.comment = Some("t".into());
    full.indexes = vec![index("i", &["a"])];
    full.checks = vec![CheckConstraint {
        name: Some("c".into()),
        expression: "a > 0".into(),
    }];
    full.foreign_keys = vec![reference("fk", "a", "t")];
    let mut bare = table(vec![typed("a", "integer")]);
    bare.table_name = "renamed".into();
    for (before, after) in [(&full, &bare), (&bare, &full)] {
        for dialect in DIALECTS {
            for op in diff_tables(before, after, dialect, &Renames::default()) {
                let script = alter_table(after, std::slice::from_ref(&op), dialect);
                assert!(
                    !script.statements.is_empty() || !script.unexpressed.is_empty(),
                    "{dialect:?} says nothing of {op:?}"
                );
            }
        }
    }
}

#[test]
fn a_definition_groups_the_columns_of_a_key() {
    let fk = |name: &str, position, column: &str| ForeignKey {
        column: column.into(),
        referenced_table: "t".into(),
        referenced_column: column.into(),
        referenced_database: Some("app".into()),
        constraint_name: Some(name.into()),
        position,
        ..Default::default()
    };
    let schema = TableSchema {
        columns: vec![TableColumn {
            name: "a".into(),
            data_type: "int".into(),
            ..Default::default()
        }],
        foreign_keys: vec![
            fk("x", 0, "a"),
            fk("x", 1, "b"),
            fk("y", 0, "a"),
            ForeignKey {
                is_virtual: true,
                ..fk("v", 0, "a")
            },
        ],
        indexes: vec![
            TableIndex {
                name: "excluded".into(),
                is_constraint: true,
                ..Default::default()
            },
            TableIndex {
                name: "i".into(),
                columns: vec!["lower(a)".into()],
                definition: Some("CREATE INDEX i ON app.t USING btree (lower(a))".into()),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let definition = TableDefinition::from_schema(&schema, &Namespace::new("app"), "t");
    let keys: Vec<_> = definition
        .foreign_keys
        .iter()
        .map(|key| (key.label(), key.columns.join("+"), &key.ref_database))
        .collect();
    assert_eq!(
        keys,
        [
            ("x".to_string(), "a+b".to_string(), &None),
            ("y".to_string(), "a".to_string(), &None)
        ]
    );
    assert_eq!(definition.indexes.len(), 1);
    assert_eq!(
        definition.indexes[0].body.as_deref(),
        Some("USING btree (lower(a))")
    );
    let json = serde_json::to_value(&definition).unwrap();
    assert_eq!(json["columns"][0]["type"], "int");
    assert_eq!(
        serde_json::from_value::<TableDefinition>(json).unwrap(),
        definition
    );
}

#[test]
fn a_duckdb_schema_is_listed_as_a_database() {
    let namespace = Namespace::new("app");
    assert_eq!(
        DdlDialect::DuckDb.qualify(&namespace, "orders"),
        r#""app"."orders""#
    );
}
