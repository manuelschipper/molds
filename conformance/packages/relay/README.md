# Relay conformance package

This internal fixture copies molds one way from a source project into another
project. The destination mold keeps its local state and identity; its title,
`relay.source` section, and `ext.relay.origin` field contain the latest source
snapshot and provenance.

```sh
psql "$MOLDS_ADMIN_URL" -X -v ON_ERROR_STOP=1 \
  -f conformance/packages/relay/bootstrap.sql
chmod 700 conformance/packages/relay/molds-relay
PATH="$PWD/conformance/packages/relay:$PATH" molds relay install
export MOLDS_RELAY_URL='postgres://APP_USER:APP_PASSWORD@HOST/other'
export MOLDS_RELAY_EXT_URL='postgres://EXT_USER:EXT_PASSWORD@HOST/other'
export MOLDS_RELAY_RO_URL='postgres://RO_USER:RO_PASSWORD@HOST/other'
export MOLDS_RELAY_INSTALLATION_ID='0123456789abcdef0123456789abcdef'
export MOLDS_RELAY_PROJECT='shared'
molds relay sync
molds relay sync --state closed
```

`--state` is an admission filter: a source mold must be in that state when
first copied. Once mapped, later revisions continue to relay regardless of
state. Molds carrying `ext.relay.origin` are never admitted, preventing two
relays from recursively copying each other's output.

Destination create and update requests use installation-, mold-, and
revision-derived idempotency keys. The provenance field also closes the
ambiguous-commit gap before the local mapping is recorded. An epoch reset
replays safely from the new start cursor.

Uninstall removes only `ext_relay`; destination molds are external effects
and are reported but retained.

One Relay installation is bound to one source molds project per database.
Install, synchronization, and uninstall commands refuse a different selected
source project.
