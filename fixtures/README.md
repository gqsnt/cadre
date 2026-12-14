# Framework regression fixtures

These three earlier applications still run in the Cargo workspace. They keep the [original regression cases](../docs/examples/regressions.md) executable while the [nine product examples](../docs/examples/README.md) evolve independently. The [raw Backroom baseline](../examples/backroom-raw) stays in its original location.

| Cargo package | Purpose |
|---|---|
| [starter](starter) | Minimal SQLite notes app, migrations, form and JSON |
| [backroom](backroom) | Mounted routes, refund permissions and replay, jobs, session changes and dependency checks |
| [dispatch](dispatch) | Two databases, scoped workers, provider callbacks and PostgreSQL operations |

From the repository root, run the three suites together with PostgreSQL 18 required.

```sh
CADRE_REQUIRE_POSTGRES=1 cargo test --offline -p starter -p backroom -p dispatch
```

The account starter uses the package `starter-kit`. The current shipping site uses `dispatch-next`. The demo launcher selects them with `starter` and `dispatch` respectively. Existing local databases are separate from disposable demos.
