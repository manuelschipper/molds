# Result-gate conformance profile

This internal fixture is a profile package with one pre-write hook. Any proposed document whose
final state is `closed` must contain a nonempty `Result` section. A batch may
add the section and close the mold together because the hook validates the
typed final proposed state.

```sh
molds profile install ./conformance/packages/gate
molds projects create gated
molds profile activate gate@0.1.0 --project gated
molds profile show --project gated
```

The profile owns the project's vocabulary, project-wide audit, and hook. There is
no repository hook installation or local approval step. Activate `default`
before removing the local package.
