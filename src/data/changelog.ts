// SPDX-License-Identifier: Apache-2.0

export interface ChangelogItem {
  title: string;
  description: string;
  type: 'feature' | 'improvement' | 'fix';
  proOnly?: boolean;
}

export interface ChangelogEntry {
  version: string;
  date: string;
  items: ChangelogItem[];
}

/**
 * Changelog entries for the What's New panel.
 * Keep entries in reverse-chronological order (newest first).
 * Strings are literal text (not i18n keys) — release notes are factual and language-neutral.
 */
export const CHANGELOG: ChangelogEntry[] = [
  {
    version: '0.1.45',
    date: '2027-01-01',
    items: [
      {
        title: 'Local branches of SQLite and DuckDB databases',
        description:
          'Right-click a connection and create a branch: a copy on your machine in which you can change anything. The original is only read. Reset the branch to start over, or delete it when you are done. The free version keeps one branch at a time; Pro removes the limit.',
        type: 'feature',
      },
      {
        title: 'Sensitive columns are replaced in the copy',
        description:
          'Emails, names, phone numbers and other columns that look sensitive get substitute values before anything is written to the branch. Values keep their type, stay unique, and foreign keys still join. You can copy a column as it is after confirming it; Pro lets you choose the masking of every column.',
        type: 'feature',
      },
      {
        title: 'See what a branch changed',
        description:
          'The Changes screen lists the rows added, modified and deleted, the schema changes, and the rows that also changed in the original since the copy.',
        type: 'feature',
      },
      {
        title: 'Bring a branch back as scripts',
        description:
          'QoreDB writes a migration for the schema and a script for the rows. Conflicts, masked values and tables without a primary key are left out, each with its reason. Nothing is run on the original database for you.',
        type: 'feature',
        proOnly: true,
      },
      {
        title: 'App lock',
        description:
          'Set a password in Settings > Security: QoreDB asks for it at startup, after a period of inactivity, or when you choose Lock now. Your tabs, drafts and running queries stay as they are; the Instant Data API stops.',
        type: 'feature',
      },
      {
        title: 'The query library is free',
        description:
          'Save, search, open and run your queries without a licence, favorites included. Folders, tags, variables, import and export stay in Pro.',
        type: 'improvement',
      },
      {
        title: 'Cross-database federation is now part of Pro',
        description:
          'A query over several connections needs a Pro licence from this version on. The queries you saved are kept.',
        type: 'improvement',
      },
      {
        title: 'Complete results in the editor',
        description:
          'A query result could show rows twice, and its list stopped at 50 rows with no way to reach the rest. Every row is now shown once and can be scrolled to.',
        type: 'fix',
      },
      {
        title: 'Transactions typed in the editor',
        description:
          'BEGIN, COMMIT and ROLLBACK typed in the editor could run on different connections, so a rollback did not always undo the changes. They now work like the buttons, and the indicator shows the real state of the transaction, even when the server ended it. An AI agent can no longer end a transaction you opened.',
        type: 'fix',
      },
      {
        title: 'Scripts with their own transaction',
        description:
          'In the editor and the SQL import, a script with BEGIN and COMMIT could run on several connections: SQLite answered that the database was locked, and other engines did not group the changes. It now runs as one transaction, rolled back if a statement fails.',
        type: 'fix',
      },
      {
        title: 'Your SQL is sent as you wrote it',
        description:
          'Statements were rewritten before being sent, which could change or break a script: comments and hints lost, some procedures and triggers refused.',
        type: 'fix',
      },
      {
        title: 'Read-only and production protections',
        description:
          'Some statements got past the read-only mode of a connection or ran without the production confirmation, the import of an SQL file among them. The database itself now also refuses writes on a read-only connection, where it offers that mode.',
        type: 'fix',
      },
      {
        title: 'Safer backup and restore',
        description:
          'Backups follow the SSH tunnel, proxy and TLS settings of the connection. A failed backup keeps the previous file and is reported as failed. A restore stops at the first error, is refused on a read-only connection and asks you to type the name of the target.',
        type: 'fix',
      },
      {
        title: 'Every row of a sorted table',
        description:
          'Going through a sorted table could skip rows or show them again: columns with empty values on most databases, enumerations, binary, JSON and long decimal columns, arrays in MongoDB. MySQL numbers above 9,223,372,036,854,775,807 are no longer shown as negative.',
        type: 'fix',
      },
      {
        title: 'Edits on ClickHouse',
        description:
          'ClickHouse lets several rows share the same key, and editing or deleting one changed them all. QoreDB now refuses the operation in that case, and pages no longer skip rows.',
        type: 'fix',
      },
      {
        title: 'HTML export',
        description:
          'A value that contains HTML could run code when the exported file was opened. Values are now always shown as text. Export again the files you share.',
        type: 'fix',
      },
      {
        title: 'Progress of data contracts',
        description:
          'The contracts screen did not follow a run in progress, and its alerts were never shown.',
        type: 'fix',
      },
      {
        title: 'Work in progress is kept',
        description:
          'Escape no longer closes the tab you are working in, a notebook comes back as you left it, sandbox changes survive a restart, and editing a text keeps its line breaks. An export no longer runs a statement that writes a second time.',
        type: 'fix',
      },
      {
        title: 'Actions run on the connection of their tab',
        description:
          'After switching to another connection, a tab left open could send its query or its edit to the wrong database. Each tab now stays bound to its own connection. When that connection is unreachable, the tab says so and lets you copy its query.',
        type: 'fix',
      },
      {
        title: 'An edit that changes nothing is an error',
        description:
          'Editing or deleting a row that no longer exists, or whose key is binary, was reported as successful. QoreDB now finds the rows with a binary key, and says when a row was not found.',
        type: 'fix',
      },
      {
        title: 'Exact values on SQL Server and MySQL',
        description:
          'Long decimals, money, time zones, negative times and values other than 0 and 1 in a TINYINT(1) are shown as the server holds them, and MySQL texts with a binary collation are shown as text. On SQL Server, a login in a language that writes the day first no longer swaps the day and the month, and sql_variant, hierarchyid and geography columns can be displayed.',
        type: 'fix',
      },
      {
        title: 'SQL Server statements really stop',
        description:
          'A cancelled statement, or one past its time limit, kept running on the server and could still write. It is now stopped, without any special permission. Connecting to a server that is down fails at once, with the reason.',
        type: 'fix',
      },
      {
        title: 'MySQL backups include routines and events',
        description:
          'Complete and schema-only backups left out stored procedures, functions and scheduled events without saying so. They are now included, and QoreDB warns you when your account may not read them.',
        type: 'fix',
      },
      {
        title: 'SQLite table count includes views',
        description:
          'The total shown for a SQLite database left out its views while the list showed them.',
        type: 'fix',
      },
      {
        title: 'Migrations stop instead of guessing',
        description:
          'A section written --migrate:down, without the space, was run together with the up section. It is now read as its own section, and a marker that cannot be read is refused. A COMMIT or ROLLBACK inside a migration is refused too: a failed migration could be recorded as applied. qore migrate --database now opens the database you name on PostgreSQL and SQL Server.',
        type: 'fix',
      },
      {
        title: 'Rebuilding a SQLite table keeps the linked rows',
        description:
          'A migration that rebuilt a table could empty the tables that refer to it. It now stops and says so, and the usual PRAGMA foreign_keys = OFF is honoured, with a check of the references before the end.',
        type: 'fix',
      },
      {
        title: 'Masked columns stay masked for AI agents',
        description:
          'A query written by an AI agent could show a masked value under another name. Such queries are now refused. In the assistant, text is withheld when a query renames or combines a sensitive column. An agent can no longer read files or URLs through DuckDB, nor end your open transaction with a schema change on MySQL.',
        type: 'fix',
      },
      {
        title: 'Notebook values follow the quoting of the database',
        description:
          'A value that held a backslash could end its quotes on MySQL, ClickHouse, BigQuery and Snowflake. Values are no longer written inside a text or a comment either, numbers excepted.',
        type: 'fix',
      },
      {
        title: 'A saved password stays with its server',
        description:
          'In a shared workspace, the connection file can be edited by others. When its server, encryption or tunnel changed since the password was saved, QoreDB no longer sends the password: it asks you to check the connection and to enter it again. The PGHOSTADDR variable of the system no longer redirects PostgreSQL connections either.',
        type: 'fix',
      },
      {
        title: 'Plugins ask again when they want more',
        description:
          'An update that asks for other hosts, folders or secrets loses the consent given before, and a plugin installed from the marketplace now shows what it asks for. A plugin can no longer reach a host you did not approve through a redirect.',
        type: 'fix',
      },
      {
        title: 'Fewer secrets in the history and the logs',
        description:
          'Passwords written between double quotes or dollar signs, after an escaped quote, in a search request or in a Redis HELLO are now removed from what QoreDB stores.',
        type: 'fix',
      },
      {
        title: 'Parameters of the local API',
        description:
          'An endpoint with a parameter inside quotes or a comment is refused: the value of a request could change the query.',
        type: 'fix',
      },
      {
        title: 'First administrator of QoreDB Server',
        description:
          'Creating the first account now asks for the token of the server, so nobody else can take a new instance. Without a token, it is only possible from the machine itself.',
        type: 'fix',
      },
      {
        title: 'Federated queries read the right data',
        description:
          'Two tables of the same name in different schemas or databases are told apart, decimals and dates keep their exact value, and a name that fits several sources is refused instead of read from one of them. Cancel stops the query.',
        type: 'fix',
      },
      {
        title: 'Schema comparison says what it leaves out',
        description:
          'Changes that a migration cannot write, such as an enum type, a storage engine or a hidden index, are now listed instead of ignored. Views, routines and sequences are still not compared, and the screen says so.',
        type: 'fix',
      },
      {
        title: 'Generated migrations run in the right order',
        description:
          'Computed columns are dropped before the columns they read and added after them, a MySQL key under an auto-increment column is replaced in one step, and a computed column whose source would come back empty is left for you to review.',
        type: 'fix',
      },
      {
        title: 'Undo scripts of Time Travel',
        description:
          'The generated SQL leaves out the columns the database computes, and writes identity columns, arrays and JSON in a form that PostgreSQL and SQL Server accept.',
        type: 'fix',
      },
      {
        title: 'Replays count written rows',
        description:
          'Comparing two recordings now takes into account how many rows a write changed. Record sessions with writes again to benefit from it.',
        type: 'fix',
      },
      {
        title: 'Unreadable project files are kept',
        description:
          'A damaged or conflicted file of the .qoredb folder is no longer replaced by an empty one when you save.',
        type: 'fix',
      },
      {
        title: 'Data contracts',
        description:
          'Patterns such as \\d+ work on MySQL, SQL Server shows samples of the rows that break a rule, and checks wait while a PostgreSQL transaction is open instead of putting it at risk.',
        type: 'fix',
      },
      {
        title: 'MongoDB commands in the syntax of the shell',
        description:
          '`db.users.find({…}).sort({…}).limit(10)`, `insertOne`, `updateMany`, `aggregate` and the other usual methods now run as written. They used to return nothing or report a success without writing. Anything QoreDB does not understand is refused.',
        type: 'fix',
      },
      {
        title: 'Documents keep their types',
        description:
          'Editing a MongoDB document no longer changes the type of its numbers and identifiers, and a field that you remove is removed.',
        type: 'fix',
      },
      {
        title: 'Large integers inside documents',
        description:
          'JSON values keep every digit of their integers when you view, edit, copy or export them. Numeric columns of a result sort by value.',
        type: 'fix',
      },
      {
        title: 'Columns of the same name',
        description: 'A join that returns two columns named `id` shows both, and exports both.',
        type: 'fix',
      },
      {
        title: 'Export of a filtered table',
        description:
          'Exporting a filtered or sorted table writes the rows you see, in their order, instead of the whole table.',
        type: 'fix',
      },
      {
        title: 'Snapshots of whole tables',
        description:
          'A snapshot reads the whole table, up to 100,000 rows, not only the rows already loaded. A partial snapshot is marked, and a comparison with it no longer suggests deletions.',
        type: 'fix',
      },
      {
        title: 'CSV import',
        description:
          'Rows with too many or too few fields are refused, the errors are shown, and an import that stops leaves nothing behind. Empty text and NULL are told apart, and binary columns are read as bytes.',
        type: 'fix',
      },
      {
        title: 'Copy as SQL and patches',
        description:
          'Binary, JSON and array values are written in the syntax of the database, with quoted names.',
        type: 'fix',
      },
      {
        title: 'Filters on ClickHouse and Elasticsearch',
        description:
          'The filters of the grid are applied, and so is the search on ClickHouse. Elasticsearch 8 indexes can be browsed. ClickHouse decimals keep all their digits.',
        type: 'fix',
      },
      {
        title: 'Redis commands',
        description:
          'Empty arguments and `\\n` are kept, commands run in the database you are looking at, and a cancelled `BLPOP` no longer blocks the session. Numbers are shown as they are stored.',
        type: 'fix',
      },
      {
        title: 'SQLite and DuckDB files',
        description:
          'Testing a connection no longer creates or changes a file. File names with `%` or `?` open the right file, and a read-only connection leaves the file as it is.',
        type: 'fix',
      },
      {
        title: 'Rows returned by SQL Server',
        description: '`UPDATE … OUTPUT` and procedures show their rows.',
        type: 'fix',
      },
      {
        title: 'AI assistant',
        description:
          'Leaving the assistant during an answer stops the run and keeps the conversation.',
        type: 'fix',
      },
      {
        title: 'Triggers in production',
        description:
          'Enabling or disabling a trigger of a production database asks for a confirmation.',
        type: 'fix',
      },
      {
        title: 'Your text stays in the editor',
        description:
          'Running a MongoDB, Elasticsearch or Lua query no longer puts the first text of the editor back in place of what you typed.',
        type: 'fix',
      },
      {
        title: 'Crash report under the new version window',
        description:
          'After an update, the notice about a crash report could be neither opened nor closed while the window presenting the new version was shown. It now waits for that window to close.',
        type: 'fix',
      },
      {
        title: 'History on Neon, Supabase and TimescaleDB',
        description:
          'The history of a table stayed empty on these databases. It now records your changes with their values before and after. The button is hidden where history is not available, such as MySQL.',
        type: 'fix',
      },
      {
        title: 'Exports on macOS',
        description:
          'The export of a comparison, a migration script, the history of a table, the audit log or the profiling data saved nothing on macOS. QoreDB now asks where to save the file.',
        type: 'fix',
      },
      {
        title: 'Sandbox on MongoDB',
        description:
          'The sandbox button was shown on MongoDB and DocumentDB collections, but edits went straight to the database. It is no longer offered there.',
        type: 'fix',
      },
      {
        title: 'SQLite triggers',
        description:
          'The source of a trigger opens, its event is no longer read from the statements inside it, and actions that SQLite does not have are hidden.',
        type: 'fix',
      },
      {
        title: 'Menus and command palette',
        description:
          'Entries that did nothing are gone or now work: the ER diagram opens from the palette, and the sidebar has a shortcut (Ctrl+B or Cmd+B).',
        type: 'fix',
      },
      {
        title: 'Contract alerts',
        description:
          'When a change made in the grid breaks a data contract, a message now says which one.',
        type: 'fix',
      },
      {
        title: 'Licence key',
        description:
          'A key that the installed version cannot read is kept instead of being erased, and an expired licence ends without a restart.',
        type: 'fix',
      },
      {
        title: 'Logs attached to a bug report',
        description:
          'The log file was nearly empty: errors of the interface, the drivers and the plugins are now written to it. An error message of a database can quote a value: read the file before you share it.',
        type: 'fix',
      },
      {
        title: 'Descriptions of Pro features',
        description:
          'The upgrade screens announced options that do not exist, such as a GraphQL endpoint or the restoration of whole tables. They now describe what the application does.',
        type: 'fix',
      },
      {
        title: 'Queries on several open connections',
        description:
          'A connection named like one of its databases or schemas had its ordinary queries sent to federation, where they failed. They now run on the connection.',
        type: 'fix',
      },
      {
        title: 'Confirming in production',
        description:
          'A confirmed statement such as ALTER TABLE … ADD COLUMN no longer fails with “confirmation required”, and notebooks ask before they change a production database, as the editor does.',
        type: 'fix',
      },
      {
        title: 'Work kept',
        description:
          'Switching workspace asks before closing tabs with unsaved text, the disconnection after 30 minutes waits for a running query, an export or an open transaction, and an export shows its end after its tab is left.',
        type: 'fix',
      },
      {
        title: 'Values in queries',
        description:
          'A text parameter or notebook variable keeps its line breaks, a negative number after a minus sign no longer starts a comment, and running a query from the history whose values were replaced by [REDACTED] asks first.',
        type: 'fix',
      },
      {
        title: 'Smaller fixes',
        description:
          'Unreadable settings no longer stop the application at startup, a full local storage no longer reports a finished query as failed, “Save and connect” saves one connection however many attempts it takes, a federation query can be cancelled from the editor, a cancellation that fails says so, errors of the native side keep their message instead of a bare “Error”, the Ctrl+Shift shortcuts of notebooks work, and missing plurals and translations were added.',
        type: 'fix',
      },
      {
        title: 'Disconnecting asks first',
        description:
          'Closing the last tab of a connection, going to a tab of another connection or disconnecting now asks first when a transaction is open or when a query, an import or an export is running.',
        type: 'fix',
      },
      {
        title: 'Table changes in production',
        description:
          'The table designer asks you to confirm on a production connection instead of being refused.',
        type: 'fix',
      },
      {
        title: 'Scripts on PostgreSQL and MySQL',
        description:
          'After an error in a PostgreSQL transaction, ROLLBACK works again. In a transaction, a query that fails shows its own error, not the one of the interrupted transaction. In a MySQL script, ROW_COUNT() describes your last statement.',
        type: 'fix',
      },
      {
        title: 'Expiry of Redis strings',
        description: 'Editing the value of a string keeps its time to live.',
        type: 'fix',
      },
      {
        title: 'Schema migrations say what they delete',
        description:
          'A migration warns before it deletes a table or a column with its data, which is also how a renaming appears.',
        type: 'fix',
      },
      {
        title: 'Missing translations',
        description:
          'A few buttons and messages showed an internal name such as common.refresh, and seven languages kept some texts in English. All languages are now complete.',
        type: 'fix',
      },
    ],
  },
  {
    version: '0.1.44',
    date: '2026-12-27',
    items: [
      {
        title: 'PostgreSQL edits store exactly what you typed',
        description:
          'Editing a cell could store a wrong number without any error: typing 3 right after 1.5 in a numeric column wrote a value close to zero. Row forms, CSV imports, the sandbox and filters went through the same path. Values now travel as text and PostgreSQL converts them itself. Check numeric cells edited with an earlier version.',
        type: 'fix',
      },
      {
        title: 'Dates, enums, arrays and NULL can be edited on PostgreSQL',
        description:
          'Every column that is not text refused some edits, NULL included. They are now accepted, and infinite dates, ranges, intervals, composite and enum arrays show as PostgreSQL prints them. Binary values are read back from the base64 they are shown and exported in.',
        type: 'fix',
      },
      {
        title: 'Migrations run one at a time, in order',
        description:
          'Two people, or the app and a script, can no longer apply migrations to the same database at once. Applying a version out of order is refused unless you accept it, versions recorded without a file are listed, and PostgreSQL and DuckDB migrations can target a schema. A file Git checked out with Windows line endings no longer counts as edited.',
        type: 'feature',
      },
      {
        title: 'qore migrate',
        description:
          'Apply the migrations of a workspace from a terminal or a CI job with qore migrate status, plan and apply. Each connection has its own switch for it, off by default, and production asks for --confirm-production.',
        type: 'feature',
      },
      {
        title: 'The structure of tables is read in full',
        description:
          'Types keep their length and precision, and composite foreign keys, checks, computed and identity columns, comments, partial and expression indexes are all described. The table dialogs show them and no longer drop what they did not show.',
        type: 'improvement',
      },
      {
        title: 'Table dialogs write DDL that runs',
        description:
          'Changing several properties of a MySQL column no longer undoes some of them, SQL Server types keep their length, and altering a table works on Supabase, Neon, TimescaleDB and MotherDuck. Shortening a PostgreSQL text column is refused when a value does not fit, instead of cutting it.',
        type: 'fix',
      },
      {
        title: 'Generated migrations run as they are',
        description:
          'Tables are created and dropped in the order their foreign keys require, checks, comments and computed columns are included, and the name of the MySQL database is no longer written. What QoreDB cannot compare is listed. Recapture your baselines to benefit from it.',
        type: 'improvement',
        proOnly: true,
      },
      {
        title: 'Schema exports can be replayed',
        description:
          'Tables are written in the order of their foreign keys, with everything QoreDB reads of them. Views, which used to be exported as tables, are now only listed.',
        type: 'fix',
      },
      {
        title: 'CSV imports and row forms keep your values',
        description:
          'Postal codes such as 01234 keep their zero, long numbers and decimals are no longer rounded, and text typed into a number field is refused instead of being saved as NULL.',
        type: 'fix',
      },
      {
        title: 'CockroachDB works again',
        description: 'Queries, tables and cancellation failed on current versions of CockroachDB.',
        type: 'fix',
      },
      {
        title: 'SQLite 3.54',
        description:
          'Brings the end of month and end of year date modifiers and a security fix. The rows that a PRAGMA returns are now shown.',
        type: 'improvement',
      },
      {
        title: 'DuckDB errors no longer break the connection on Windows',
        description:
          'After a cancelled query, the next one failed, and some errors could close the application. The Windows build of DuckDB was compiled without support for its own exceptions. DuckDB is now 1.5.5 on every system.',
        type: 'fix',
      },
    ],
  },
  {
    version: '0.1.43',
    date: '2026-12-27',
    items: [
      {
        title: 'Hidden and favorite databases',
        description:
          'Right-click a database to hide it from the sidebar, the dashboard and full-text search, or mark it as favorite so it stays on top and opens with the connection. Choices are kept per connection.',
        type: 'feature',
      },
      {
        title: 'Runs on processors without AVX2',
        description:
          'Linux and Windows builds crashed at launch on older x86-64 processors. They now start on any processor with SSE4.2 (about 2009 and later).',
        type: 'fix',
      },
      {
        title: 'The grid keeps its horizontal position',
        description:
          'Sorting, filtering or refreshing no longer scrolls a wide table back to its first column.',
        type: 'fix',
      },
      {
        title: 'Diff exports no longer lose columns',
        description:
          'A result column named _status or _key replaced the row metadata in JSON exports. Each row is now { status, key, values, previous? } and the file carries formatVersion 2: scripts reading the previous shape need an update.',
        type: 'fix',
        proOnly: true,
      },
      {
        title: 'Double-clicking Apply no longer blocks migrations',
        description:
          'Starting the same migration twice could freeze that run and every later one until the app was restarted. The second run is now refused.',
        type: 'fix',
      },
      {
        title: 'Steadier full-text search',
        description:
          'Results follow the order of the databases instead of whichever answers first, and long previews with accents or non-Latin text no longer interrupt the search.',
        type: 'fix',
      },
    ],
  },
  {
    version: '0.1.42',
    date: '2026-12-03',
    items: [
      {
        title: 'Ad-hoc SQL parameters in the Query Editor',
        description:
          'Detect $1, :param, @param, and {{param}} placeholders directly in the main SQL editor with a toolbar badge, modal parameter dialog with live SQL preview, and safe single-pass literal substitution before execution.',
        type: 'feature',
      },
      {
        title: 'Notebook charts & inter-cell references unlocked for all users',
        description:
          'Chart cells (bar, line, pie, scatter) and inline #label editing for inter-cell references ($label.column / $label.rows) are now available in Core (Apache-2.0).',
        type: 'improvement',
      },
      {
        title: 'Migration Blast Radius',
        description:
          'Analyze migration UP scripts against AST DDL hazards, recent audit traffic, workspace assets (.qoredb/ queries, notebooks, contracts, replay sets), and optional live data preflight checks.',
        type: 'feature',
      },
      {
        title: 'Headless CI runner for Data Contracts & Replay Sets',
        description:
          'Run `qore contract list|run` and `qore replay list|run` from the CLI with `--format json|junit`, honoring connection exposure, read-only guards, and column masking. Executing runs requires a Pro license (`QOREDB_LICENSE_KEY` in CI or an activated desktop license).',
        type: 'feature',
        proOnly: true,
      },
      {
        title: 'Visual Data Diff SQL patch export',
        description:
          'Export or copy driver-quoted INSERT, UPDATE, and DELETE SQL statements directly from Visual Data Diff results.',
        type: 'feature',
        proOnly: true,
      },
      {
        title: 'Schema-faithful Data Generator & Instant Data API hardening',
        description:
          'Data Generator enforces varchar/char lengths, tinyint/smallint bounds, single-column uniqueness, and non-null FKs on empty parents. Instant Data API caps endpoints at 64, clamps page_size up to 10,000, enforces a 30s query timeout, and supports non-destructive endpoint updates.',
        type: 'improvement',
        proOnly: true,
      },
      {
        title: 'Strict consent defaults & backend query confirmation tokens',
        description:
          'Plugin consent pre-checks only log and storage capabilities; dangerous production queries now require single-use backend confirmation tokens. Stale documentation claims and doc-comments are resolved.',
        type: 'fix',
      },
    ],
  },
  {
    version: '0.1.41',
    date: '2026-11-12',
    items: [
      {
        title: 'Plugin cell actions and previews',
        description:
          'WASM plugins can add actions to the cell context menu and preview renderers. They return text, badges, JSON or tables drawn by QoreDB, and run without network, file or secret access.',
        type: 'feature',
      },
      {
        title: 'TimescaleDB hypertables',
        description:
          'Hypertables are flagged in the explorer; the Info tab shows their dimensions, chunk interval, chunk count, compression and retention policies.',
        type: 'feature',
      },
      {
        title: 'Elasticsearch and OpenSearch mappings',
        description:
          'Expand an index in the sidebar to browse its mapping: nested properties, field types and keyword/text sub-fields.',
        type: 'feature',
      },
      {
        title: 'Semantic context for AI',
        description:
          'Annotate tables and columns in .qoredb/context.json, shared through Git. The assistant and the agent use it when generating and explaining queries.',
        type: 'feature',
        proOnly: true,
      },
      {
        title: 'Faster federated queries',
        description:
          'Only the columns a query uses are fetched, simple WHERE filters run on the source, and recent source reads are cached for the session.',
        type: 'improvement',
        proOnly: true,
      },
      {
        title: 'Fix with AI and richer AI actions',
        description:
          'Fix a failed query from its error, explain results in the assistant thread, and summarize or document from notebooks.',
        type: 'improvement',
        proOnly: true,
      },
      {
        title: 'Resizable panels and local data center',
        description:
          'Sidebar, AI panel and editor split resize with mouse or keyboard and are remembered per workspace. Settings show local data size per category and can purge it.',
        type: 'improvement',
      },
      {
        title: 'SSH agent and PostgreSQL client certificates',
        description:
          'Authenticate SSH tunnels through your SSH agent, and connect to PostgreSQL with a CA, client certificate and key.',
        type: 'feature',
      },
      {
        title: 'Accessibility',
        description:
          'Panel splitters are announced with their size, query progress is announced to screen readers, and search and library dialogs keep keyboard focus inside.',
        type: 'improvement',
      },
      {
        title: 'Safer safety rules',
        description:
          'Dangerous statements are detected from the parsed SQL, so comments and strings no longer fool the rules. Generated data respects Sandbox mode, and full local storage is reported instead of failing silently.',
        type: 'fix',
      },
    ],
  },
  {
    version: '0.1.40',
    date: '2026-10-11',
    items: [
      {
        title: 'Workspace and saved-data integrity',
        description:
          'Saved documents and connection actions stay tied to their workspace; file writes are atomic.',
        type: 'fix',
      },
      {
        title: 'Inline editing and keyboard focus',
        description:
          'Edits preserve loaded pages and focus. Escape cancels the cell without closing its tab.',
        type: 'fix',
      },
      {
        title: 'Exact federated results',
        description:
          'Result types and exact values are preserved; source decimals above 28 digits are rejected.',
        type: 'fix',
        proOnly: true,
      },
      {
        title: 'History and bulk-write safeguards',
        description:
          'Workspace origins, masking, retention and bulk-write validation are enforced.',
        type: 'fix',
      },
      {
        title: 'Linux packaging',
        description:
          'Fixes AppImage builds with modern libraries and includes CLI/MCP tools in AUR.',
        type: 'fix',
      },
    ],
  },
  {
    version: '0.1.39',
    date: '2026-09-16',
    items: [
      {
        title: 'MCP server for AI agents',
        description:
          'qore-mcp now ships with the app and exposes eleven read-only tools (preview, schema search, explain, namespace-scoped queries, saved queries from the workspace library with their variables), qore:// table resources and three prompts to Claude Desktop, Claude Code, Cursor and any MCP client.',
        type: 'feature',
      },
      {
        title: 'Federated queries for agents',
        description:
          'MCP clients can join tables across exposed connections with run_federated_query. The call is audited, capped by the safety policy row limit and checked against the license each time.',
        type: 'feature',
        proOnly: true,
      },
      {
        title: 'Column masking',
        description:
          'Mask columns per connection (hidden, partial or hashed), or let QoreDB detect sensitive names. Masked values replace the real ones in the grid, exports, federated queries, the Data API and agent answers; masked columns cannot be edited, and agents cannot filter, sort or alias them to read them back.',
        type: 'feature',
        proOnly: true,
      },
      {
        title: 'Federation cannot reach local files',
        description:
          'Once the source rows are loaded, the DuckDB engine behind cross-database federation loses access to files, URLs and extensions, in the Federation panel as in agent calls.',
        type: 'fix',
      },
      {
        title: 'Connections reach agents only on opt-in',
        description:
          'Settings > AI agents and the connection form carry an "Expose to AI agents" switch that gates MCP and CLI access. Existing connections stay hidden until you enable it; exposed sessions are forced read-only, follow the safety policy and close after ten idle minutes.',
        type: 'improvement',
      },
      {
        title: 'Query trends',
        description:
          'The audit log gains a Trends tab: the most frequent queries over 7, 14 or 30 days with runs, P50, P95, error rate and a daily P95 sparkline, computed from the audit file so they survive restarts.',
        type: 'feature',
      },
      {
        title: 'Regressions, N+1 bursts and threshold alerts',
        description:
          'A query whose P95 doubles against the previous week is flagged in Trends and in the status bar. Twenty runs of the same query within two seconds raise an N+1 alert once per session. Error-rate and slow-query thresholds over 15 minutes notify in-app and land in the audit log.',
        type: 'feature',
        proOnly: true,
      },
      {
        title: 'AI agents settings',
        description:
          'A Settings section detects the qore-mcp binary, offers copy-ready client snippets, lists the exposed connections and recalls the limits applied to agents.',
        type: 'feature',
      },
      {
        title: 'Nine wire-compatible databases',
        description:
          'TiDB, StarRocks, Apache Doris and SingleStore join the MySQL family; YugabyteDB joins PostgreSQL; KeyDB and Garnet join Redis; and Azure SQL plus Azure Synapse join SQL Server with TLS enforced.',
        type: 'feature',
      },
      {
        title: 'Capabilities that match each engine',
        description:
          'The connection picker, DSN detection, query tools, migrations and documentation now recognise every identity while hiding schema actions that the compatible protocol does not actually guarantee.',
        type: 'improvement',
      },
      {
        title: 'Cassandra and ScyllaDB',
        description:
          'Wide-column browsing on a CQL client written against the protocol: native cursor pagination, row editing that requires the full primary key, and refusals for the statements that would scan the whole ring.',
        type: 'feature',
      },
      {
        title: 'Amazon Keyspaces',
        description:
          'Connect to Amazon Keyspaces with service-specific credentials. TLS is forced on port 9142, the regional endpoint is recognised, and ALLOW FILTERING is refused because every scanned row is billed.',
        type: 'feature',
      },
      {
        title: 'Snowflake',
        description:
          'Browse and query Snowflake over its SQL API with key-pair or access-token authentication. Warehouse and role are set per connection, and cancelling a statement really stops it.',
        type: 'feature',
      },
      {
        title: 'BigQuery',
        description:
          'Browse every project a service account can see, preview tables for free through storage reads, and review an automatic scan estimate before running editor queries. Explain remains available for a manual dry run.',
        type: 'feature',
      },
      {
        title: 'Azure SQL and Synapse now verify the server certificate',
        description:
          'Forcing TLS on these endpoints no longer means trusting any certificate: connections default to full verification against the system trust store. An explicit SSL mode still wins.',
        type: 'fix',
      },
      {
        title: 'Schema diff fixes for MariaDB and PlanetScale',
        description:
          'Both now generate migrations through the MySQL builders instead of falling through to a driver with no builder, which left PlanetScale unable to produce ALTER TABLE statements.',
        type: 'fix',
      },
      {
        title: 'Connection templates reach the compatible drivers',
        description:
          'A template declared for postgresql, mysql, sqlserver or redis now applies to every driver that speaks that protocol — CockroachDB, Supabase, Neon and TimescaleDB included.',
        type: 'improvement',
      },
    ],
  },
  {
    version: '0.1.38',
    date: '2026-08-21',
    items: [
      {
        title: 'Query Replay Lab',
        description:
          'Record the queries you run while you work, then replay the set after a migration or against another connection. The report says what broke, what returns a different row count, what changed in content and what got slower.',
        type: 'feature',
        proOnly: true,
      },
      {
        title: 'See the difference, not just the verdict',
        description:
          'Captured rows stay on your machine and never reach the repository, so any report row opens the baseline ↔ run diff. Ignored columns keep timestamps from reporting a change on every run.',
        type: 'feature',
        proOnly: true,
      },
      {
        title: 'Replay sets are shared through Git',
        description:
          'A set lives in .qoredb/replays/ and holds queries and expectations — never a result row, though the query text is versioned as-is. Mutations are excluded from replay by default and refused outright against production, classified from the preflight rather than from the file.',
        type: 'feature',
        proOnly: true,
      },
      {
        title: 'Compare two connections side by side',
        description:
          'Replay the same set on two live connections — production against a migrated staging, for instance — and compare the two results against each other rather than against a recording.',
        type: 'feature',
        proOnly: true,
      },
      {
        title: 'PlanetScale, Amazon DocumentDB and Dragonfly',
        description:
          'Three wire-compatible engines now have their own identity, icon and DSN detection: PlanetScale over the MySQL driver and DocumentDB over the MongoDB driver, both with TLS forced on connect, and Dragonfly over the Redis driver.',
        type: 'feature',
      },
    ],
  },
  {
    version: '0.1.35',
    date: '2026-07-27',
    items: [
      {
        title: 'Q, your database agent',
        description:
          'A dedicated chat tab where you ask in plain language. Q explores the schema, runs read-only queries and answers from the rows it actually read, showing every step and result inline.',
        type: 'feature',
        proOnly: true,
      },
      {
        title: 'Approval before anything is written',
        description:
          'Writes and cross-connection access pause the agent and ask you first. Mutations are refused outright in production, and an approval is only remembered in development and staging.',
        type: 'feature',
        proOnly: true,
      },
      {
        title: 'Conversations that survive a restart',
        description:
          'Conversations are listed, renamed and resumed across sessions. Only the messages and short tool summaries are stored — query results never touch the disk.',
        type: 'feature',
        proOnly: true,
      },
      {
        title: 'Qore AI Local',
        description:
          'Run the agent against a local model with no API key: a bundled llama-server runtime for macOS, Windows and Linux, built reproducibly, installed resumably and verified by SHA-256 against a signed manifest.',
        type: 'feature',
        proOnly: true,
      },
    ],
  },
  {
    version: '0.1.34',
    date: '2026-07-16',
    items: [
      {
        title: 'Migrations Manager',
        description:
          'Version your schema as .sql files in .qoredb/migrations/, share them through Git, and apply or roll them back against a connection. Applied state, checksum drift, and failures are tracked in the target database.',
        type: 'feature',
      },
      {
        title: 'Migration generation from schema diff',
        description:
          'Turn a schema comparison into a ready-to-run migration, with explicit warnings when the target dialect cannot express a change.',
        type: 'feature',
        proOnly: true,
      },
      {
        title: 'Migration runner safety',
        description:
          'Every statement is vetted before any of them runs, MySQL and MariaDB DDL migrations no longer report a failed run as applied, and the SQL splitter now executes exactly the SQL you wrote.',
        type: 'fix',
      },
    ],
  },
  {
    version: '0.1.33',
    date: '2026-07-02',
    items: [
      {
        title: 'SQL import workflow',
        description:
          'Import SQL files directly from a connection, with progress feedback and safer error handling.',
        type: 'feature',
      },
      {
        title: 'Database maintenance tools',
        description:
          'Run supported maintenance operations from the database tree across PostgreSQL-compatible drivers.',
        type: 'feature',
      },
      {
        title: 'Faster database navigation',
        description:
          'Tabs, the database tree, and large result views use less work while navigating and rendering.',
        type: 'improvement',
      },
    ],
  },
  {
    version: '0.1.32',
    date: '2026-06-29',
    items: [
      {
        title: 'Index suggestions',
        description:
          'Query plans can now surface actionable index suggestions with ready-to-copy SQL.',
        type: 'feature',
        proOnly: true,
      },
      {
        title: 'Cross-environment comparison',
        description:
          'Compare matching tables across development, staging, and production connections.',
        type: 'feature',
      },
      {
        title: 'Execution timing and driver polish',
        description:
          'Result grids expose clearer timing information alongside stability and compatibility fixes.',
        type: 'improvement',
      },
    ],
  },
  {
    version: '0.1.31',
    date: '2026-06-17',
    items: [
      {
        title: 'Natural-language filters',
        description:
          'Describe the rows you need and turn the request into structured table filters.',
        type: 'feature',
        proOnly: true,
      },
      {
        title: 'Test data generator',
        description: 'Generate realistic seed data while keeping schema constraints in view.',
        type: 'feature',
        proOnly: true,
      },
      {
        title: 'Parameterized notebooks',
        description: 'Reuse variables across notebook cells for repeatable database workflows.',
        type: 'improvement',
      },
    ],
  },
  {
    version: '0.1.30',
    date: '2026-06-08',
    items: [
      {
        title: 'Command-line access',
        description:
          'New qore CLI runs queries against your saved connections from scripts and CI, reusing the same vault and safety gates as the desktop app.',
        type: 'feature',
      },
      {
        title: 'MCP server',
        description:
          'Expose your connections to AI agents through a read-only MCP server, with destructive operations blocked at the source.',
        type: 'feature',
      },
      {
        title: 'Multi-statement queries',
        description:
          'Run several statements at once and browse each result set separately, with a new table context menu to open queries quickly.',
        type: 'improvement',
      },
    ],
  },
  {
    version: '0.1.29',
    date: '2026-05-21',
    items: [
      {
        title: 'Query result cache',
        description:
          'Recent table navigation is served instantly from a local cache, invalidated automatically when you change data through QoreDB.',
        type: 'feature',
      },
      {
        title: 'Plugin system',
        description:
          'Install declarative plugins that contribute SQL snippet packs, connection templates, and color themes — no code execution.',
        type: 'feature',
      },
      {
        title: 'Security hardening',
        description:
          'Per-connection query rate limiting stops runaway loops, and Tauri filesystem permissions are restricted to app and workspace directories.',
        type: 'improvement',
      },
    ],
  },
  {
    version: '0.1.28',
    date: '2026-05-17',
    items: [
      {
        title: 'Data Contracts',
        description:
          'Define and enforce schema invariants across your databases — catch breaking changes at connect time.',
        type: 'feature',
        proOnly: true,
      },
      {
        title: 'Instant Data API',
        description:
          'Expose any table as a local REST or GraphQL endpoint with zero configuration.',
        type: 'feature',
        proOnly: true,
      },
      {
        title: 'ClickHouse driver',
        description: 'New driver for ClickHouse — fast analytical queries on columnar data.',
        type: 'feature',
      },
    ],
  },
  {
    version: '0.1.26',
    date: '2026-04-22',
    items: [
      {
        title: 'SQL Server Windows Authentication (NTLM)',
        description:
          'Connect to SQL Server with DOMAIN\\user NTLM credentials instead of a SQL login. Available on Windows clients; unlocks AD-only enterprise environments.',
        type: 'feature',
      },
      {
        title: 'SQL Server Integrated Authentication (SSPI + Kerberos)',
        description:
          'Zero-password connection reusing the current OS session. Uses SSPI on Windows, and Kerberos/GSSAPI on macOS and Linux (requires a kinit ticket).',
        type: 'feature',
      },
    ],
  },
  {
    version: '0.1.21',
    date: '2026-03-19',
    items: [
      {
        title: 'Database Notebooks',
        description:
          'Multi-cell notebooks with SQL, Markdown, and Chart cells with inter-cell variable references',
        type: 'feature',
      },
      {
        title: 'Zen Mode',
        description: 'Distraction-free query editing with a single shortcut',
        type: 'feature',
      },
      {
        title: 'Mistral & Gemini AI',
        description: 'New AI providers for natural language query generation',
        type: 'feature',
      },
      {
        title: 'Transaction Management',
        description: 'BEGIN, COMMIT, ROLLBACK with statement counter in the toolbar',
        type: 'feature',
      },
      {
        title: 'Tab Pinning & Reordering',
        description: 'Pin important tabs and reorder them via context menu',
        type: 'improvement',
      },
      {
        title: 'Server-side Column Filters',
        description: 'Filter columns directly on the server for large datasets',
        type: 'improvement',
      },
      {
        title: 'EXPLAIN Plan Viewer',
        description: 'Visualize query execution plans for PostgreSQL and MySQL',
        type: 'feature',
      },
      {
        title: 'Keyboard Shortcuts Cheatsheet',
        description: 'Press ? to see all available shortcuts',
        type: 'improvement',
      },
      {
        title: 'Feature Tour',
        description: 'Guided tour for new users on first launch',
        type: 'improvement',
      },
      {
        title: 'In-app Updates',
        description: 'Check and install updates directly from the app',
        type: 'feature',
      },
      {
        title: 'Accessibility',
        description: 'ARIA roles, skip links, and improved keyboard navigation',
        type: 'improvement',
      },
    ],
  },
  {
    version: '0.1.20',
    date: '2026-03-09',
    items: [
      {
        title: 'Column Pinning',
        description: 'Pin columns left or right in the DataGrid',
        type: 'feature',
      },
      {
        title: 'Content Breadcrumb',
        description: 'Navigate database > schema > table via a breadcrumb bar',
        type: 'improvement',
      },
      {
        title: 'MongoDB Federation Fix',
        description: 'Fixed document flattening in cross-database federation queries',
        type: 'fix',
      },
    ],
  },
  {
    version: '0.1.19',
    date: '2026-03-07',
    items: [
      {
        title: 'CockroachDB Driver',
        description: 'Full support for CockroachDB with PostgreSQL wire protocol',
        type: 'feature',
      },
      {
        title: 'Routines Management',
        description: 'View, create, and drop stored procedures and functions',
        type: 'feature',
      },
      {
        title: 'Triggers & Events',
        description: 'Browse and manage database triggers and scheduled events',
        type: 'feature',
      },
      {
        title: 'Snapshots',
        description: 'Save and compare query result snapshots over time',
        type: 'feature',
      },
      {
        title: 'Connection Health',
        description: 'Automatic health monitoring with SSH tunnel reconnection',
        type: 'improvement',
      },
    ],
  },
  {
    version: '0.1.18',
    date: '2026-02-21',
    items: [
      {
        title: 'AI Assistant',
        description: 'Natural language to SQL, result explanation, and error fixing',
        type: 'feature',
      },
      {
        title: 'Cross-database Federation',
        description: 'Query multiple databases in a single SQL statement via DuckDB',
        type: 'feature',
      },
      {
        title: 'DuckDB & SQL Server Drivers',
        description: 'Two new database drivers for analytics and enterprise use',
        type: 'feature',
      },
      {
        title: 'XLSX & Parquet Export',
        description: 'Export query results to Excel and Parquet formats',
        type: 'feature',
      },
      {
        title: 'Infinite Scroll',
        description: 'Seamless lazy loading in the DataGrid for large result sets',
        type: 'improvement',
      },
      {
        title: 'ER Diagrams',
        description: 'Visual entity-relationship diagrams now available in Core tier',
        type: 'feature',
      },
    ],
  },
  {
    version: '0.1.17',
    date: '2026-02-14',
    items: [
      {
        title: 'Redis Driver',
        description: 'Full Redis integration with key browsing and command execution',
        type: 'feature',
      },
      {
        title: 'Trigger & Event Support',
        description: 'Manage triggers and scheduled events for MySQL, PostgreSQL, and SQLite',
        type: 'feature',
      },
      {
        title: 'Connection Validation',
        description: 'Improved connection testing with clearer error messages',
        type: 'improvement',
      },
      {
        title: 'Update Checks',
        description: 'Automatic update check on startup',
        type: 'improvement',
      },
    ],
  },
  {
    version: '0.1.16',
    date: '2026-02-05',
    items: [
      {
        title: 'Database Routines',
        description: 'Browse and manage PostgreSQL/MySQL functions and procedures',
        type: 'feature',
      },
      {
        title: 'Data Diff',
        description: 'Compare two query results or table snapshots side by side',
        type: 'feature',
      },
      {
        title: 'HTML Export',
        description: 'Export query results as styled HTML tables',
        type: 'feature',
      },
      {
        title: 'PostgreSQL Enum Handling',
        description: 'Improved driver support for enum types',
        type: 'fix',
      },
    ],
  },
  {
    version: '0.1.15',
    date: '2026-02-02',
    items: [
      {
        title: 'SQLite Support',
        description: 'New SQLite driver for local and file-based databases',
        type: 'feature',
      },
      {
        title: 'Streaming Export',
        description: 'Export large datasets without memory issues via streaming pipeline',
        type: 'improvement',
      },
      {
        title: 'Windows Title Bar Fix',
        description: 'Fixed window freeze on custom title bar interactions',
        type: 'fix',
      },
    ],
  },
  {
    version: '0.1.14',
    date: '2026-01-31',
    items: [
      {
        title: 'Connection URL Parsing',
        description: 'Connect via URL/DSN with real-time validation and auto-fill',
        type: 'feature',
      },
      {
        title: 'Backend Pagination',
        description: 'Server-driven pagination for consistent performance on large tables',
        type: 'improvement',
      },
    ],
  },
  {
    version: '0.1.12',
    date: '2026-01-30',
    items: [
      {
        title: 'UI/UX Overhaul',
        description: 'Complete redesign with custom title bar and modern layout',
        type: 'improvement',
      },
      {
        title: 'Full-text Search',
        description: 'Search across all tables and columns in a database',
        type: 'feature',
      },
      {
        title: 'Safety Rules Editor',
        description: 'Configure production safety rules with confirmation dialogs',
        type: 'feature',
      },
      {
        title: 'French & English',
        description: 'Full localization for both languages',
        type: 'feature',
      },
    ],
  },
];
