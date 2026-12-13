# Uninstall

If also removing the local PostgreSQL, complete the local removal below before
uninstalling the binary: it uses `molds local stop`.

Remove the binary through its install channel. For Cargo, use:

```sh
cargo uninstall molds
```

For a binary placed on `PATH` by hand, locate the exact file first with
`command -v molds`.
Binary removal leaves configuration,
bindings, profiles, extension state, and database data. Preserve anything
needed before deleting `~/.molds/` or `.molds-project` files.

To retire one project instead, run `molds projects archive NAME`. molds never
deletes a project: archive keeps its molds, events, and receipts readable,
refuses its writes, and hides it from `molds projects list`;
`molds projects unarchive NAME` undoes it. It leaves every `.molds-project`
file that selects the project; change those yourself.

## Remove the local PostgreSQL

molds never removes the PostgreSQL that local `init` created. Back it up if
needed (`molds docs operations`), then stop it and delete it with the
credential file:

```sh
set -eu
molds local stop
rm -r -- "$HOME/.molds/postgres" "$HOME/.molds/database-url"
```

Deleting it destroys the database. Provider-hosted or other self-hosted
databases must be backed up, verified, and deleted through their own control
plane or PostgreSQL administration tools.

Residue can include:

- the installed `molds` binary;
- `~/.molds/` profiles, extension state, the local PostgreSQL, and its
  pre-upgrade backups;
- `.molds-project` files in project directories;
- an operator-owned PostgreSQL database and backups;
- extension-owned schemas, executables, configuration, and processes.

Each extension must remove or report its own residue. After retained packages
and injected credentials are accounted for, local molds state removal is explicit:

```sh
rm -r -- "$HOME/.molds"
```
