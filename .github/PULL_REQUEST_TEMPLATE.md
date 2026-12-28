## Summary

<!-- What changes and why. Link the issue it addresses. -->

## Checklist

- [ ] Tests first: new behaviour is covered by tests against independent oracles.
- [ ] The tests of what changed pass locally. CI runs the `quick`, `full` and `dist` profiles of `scripts/verify.py`.
- [ ] Semantics and API docs updated (`docs/semantics.md`, `docs/python-api.md`, stubs in `python/chronograph/_native.pyi`).
- [ ] `CHANGELOG.md` updated; breaking changes listed under "Breaking".
- [ ] `acceptance/test_public.py` is unchanged.
