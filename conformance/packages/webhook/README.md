# Webhook conformance package

This internal fixture delivers committed events to an HTTP endpoint. It sends the
source cursor as the `Idempotency-Key` header, records successful deliveries,
and advances its cursor only after the external request succeeds.

```sh
psql "$MOLDS_ADMIN_URL" -X -v ON_ERROR_STOP=1 \
  -f conformance/packages/webhook/bootstrap.sql
chmod 700 conformance/packages/webhook/molds-webhook
PATH="$PWD/conformance/packages/webhook:$PATH" molds webhook install
export MOLDS_WEBHOOK_URL='https://example.test/molds'
molds webhook sync
molds webhook watch
```

An HTTP success followed by a local database failure can repeat the request,
so receivers must honor `Idempotency-Key`. The URL remains in the process
environment and is never stored in the extension schema.

Webhook delivery is an irreversible effect. On an event epoch reset, the
extension fails closed with exit 75. `molds webhook accept-reset` explicitly
skips restored history and resumes at the new tail; operators who need replay
should use a new endpoint or delivery ledger.

`watch` is a simple supervisor-friendly polling loop. The Mirror fixture covers
direct `events --follow` integration.

One Webhook installation is bound to one molds project per database. Install,
delivery, reset, and uninstall commands refuse a different selected project.
After an administrator applies only `bootstrap.sql`, status reports
`degraded` until the package migration and project binding are installed; it does
not treat the empty bootstrap schema as a complete installation.
