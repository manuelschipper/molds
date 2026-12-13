//! Rendered extension grant recipe for `molds docs extending`.

use molds_store::{
    extension_schema_uninstall_sql, isolated_extension_schema_sql, shared_extension_schema_sql,
};

const EXAMPLE_SCHEMA: &str = "ext_example";
const EXAMPLE_ROLE: &str = "molds_00000000000000000000000000000000_ext_example";

/// The generated suffix of `molds docs extending`: the exact grant SQL for a
/// shared-role and an isolated-role extension schema, and their uninstall.
pub fn extension_grant_recipe_markdown() -> String {
    let shared = shared_extension_schema_sql(EXAMPLE_SCHEMA).expect("example names are valid");
    let isolated = isolated_extension_schema_sql(
        EXAMPLE_SCHEMA,
        EXAMPLE_ROLE,
        "replace-with-generated-secret",
    )
    .expect("example inputs are valid");
    let shared_uninstall =
        extension_schema_uninstall_sql(EXAMPLE_SCHEMA, None).expect("example names are valid");
    let isolated_uninstall = extension_schema_uninstall_sql(EXAMPLE_SCHEMA, Some(EXAMPLE_ROLE))
        .expect("example names are valid");
    format!(
        r#"

## Exact extension grant recipe

The DBA applies one recipe after replacing `ext_example`. Shared-role installs
use that database installation's managed ext role; every such extension is in
the same trust domain:

```sql
{shared}```

For isolation, replace the 32 zero digits in
`molds_00000000000000000000000000000000_ext_example` with this database's
`installation_id` from `molds schema --json`, then replace the generated
password. The SQL contains the hex-encoded bytes of a known placeholder; it
must be replaced with a hex-encoded generated secret before use:

```sql
{isolated}```

Objects created later inherit read visibility for the installation's managed
ro role because default privileges are attached to the object-creator role.
Uninstall uses the matching recipe:

```sql
-- shared role
{shared_uninstall}
-- isolated role
{isolated_uninstall}```
"#
    )
}
