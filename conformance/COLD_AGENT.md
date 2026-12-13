# Cold-agent result

Date: 2026-07-22. Environment: Linux, PostgreSQL 16 in a disposable Docker
container, packaged debug `molds` binary, role-separated credentials.

A fresh agent received no repository or product context beyond a ready test
environment and the instruction to begin with `molds docs extending`. It was
forbidden to read the spec, vision, build plan, source, existing extensions, or
conformance code.

From that topic alone it built a PATH-discovered `molds-coldstamp` shell
extension. The extension called `api_v1.emit()` with
`ext.coldstamp.recorded`, then the agent invoked it through `molds coldstamp`
and observed the event through `molds events --json` in the same session. A
second invocation with the same operation key returned the original cursor and
`reused=true`; the stream still contained one extension event, authenticated as
the installation's managed ext role.

Verdict: **pass**. The docs alone were sufficient to build and observe a small
database-backed extension.

The probe exposed ambiguities around inherited environment, argument and output
forwarding, command collision order, `emit()` argument/return semantics and
limits, an ordinary PATH installation location, and who applies privileged
schema grants. Those points were folded back into the embedded topic after the
probe; the result therefore records both the initial success and the learning
the experiment was meant to produce.
