# Nine applications to develop against

Each row names one product and the moment to test first. Follow its brief together with [the implementation contract](contract.md). These are acceptance criteria. The README in each app should tell you what actually works.

| Product | First experience | Hardest decision | Local port |
|---|---|---|---|
| [Starter](starter.md) | Create an account and follow a local email | What survives a password reset? | 4100 |
| [Atelier](atelier.md) | Find a class and join a waitlist | Who gets the last seat? | 4101 |
| [Gazette](gazette.md) | Read the morning edition | Which revision can each reader see? | 4102 |
| [Commons](commons.md) | Join a conversation | Can private activity leak through secondary views? | 4103 |
| [Borrow](borrow.md) | Reserve a camera for a weekend | What if the previous borrower returns it damaged? | 4104 |
| [Onsale](onsale.md) | Buy two tickets and scan one | Who owns inventory at expiry? | 4105 |
| [Beacon](beacon.md) | Acknowledge a page and update customers | What if the escalation has already started? | 4106 |
| [Forge](forge.md) | Promote a build to production | Who approved exactly which revision? | 4107 |
| [Dispatch](dispatch.md) | Quote, purchase and track a label | How does an ambiguous provider result get resolved? | 4108 |

Starter should read like a project someone would actually clone. The next four are complete single-site applications using conventional Cadre. The last four are independent products with multiple trust boundaries and operational workflows. Their APIs serve specific clients. A browser page does not automatically warrant a JSON twin.

## Try a site locally

From the repository root on Linux with Python 3.11+, Rust 1.100.1 and the workspace dependencies cached, run one of these commands.

```sh
python3 examples/demo.py atelier
python3 examples/demo.py beacon
python3 examples/demo.py all --check
```

The launcher builds offline, migrates fresh databases, loads the product's demonstration data where applicable and starts HTTP with workers. It prints a temporary directory and a loopback URL. Ctrl+C discards that run's data. Each app has its own port and cookie name. Use different browser profiles to act as different people on the same site.

For PostgreSQL examples, install the PG18 server tools in `/usr/lib/postgresql/18/bin` or set `PG18_BIN` to their location. Run as a regular user. The launcher creates a temporary cluster on a private Unix socket. It does not need a system server. Use the individual application README for persistent data or custom configuration.

The last command checks each site in sequence, including readiness, the home page and local CSS. It does not replace the per-app workflow tests. For changes to views or styles run `tailwindcss -i styles.css -o app.css --minify` from the app directory. See [component and theme credits](../../examples/NOTICE.md).

## First sign-in

These credentials belong to the local demonstration data only. Start each product with `python3 examples/demo.py NAME`. Use the printed `CADRE_CONFIG` in a second shell for commands from the site README.

| Name | First account | Development password | Where to start |
|---|---|---|---|
| [starter](../../examples/starter-kit/README.md) | Create your own | Choose your own | Follow the command in the terminal to open your verification link. |
| [atelier](../../examples/atelier/README.md) | `claire@atelier.test` | `atelier-demo-2026` | Open the studio roster as manager. |
| [gazette](../../examples/gazette/README.md) | `editor@gazette.test` | `gazette-demo` | Open the editorial desk. |
| [commons](../../examples/commons/README.md) | `rosa@commons.test` | `commons-demo` | Visit Riverside Seed Exchange. |
| [borrow](../../examples/borrow/README.md) | `east@borrow.test` | `borrow-demo-pass` | Open East Desk inventory. |
| [onsale](../../examples/onsale/README.md) | `host@onsale.test` | `afterhours` | Publish Harbor Nights in the box office. |
| [beacon](../../examples/beacon/README.md) | `ada@beacon.example` | `beacon-demo` | Inspect an incident and view the public status page. |
| [forge](../../examples/forge/README.md) | `ada@forge.test` | `forge-demo` | Inspect Switchyard environments. |
| [dispatch](../../examples/dispatch-next/README.md) | `admin@aster.example` | `dispatch-demo` | Open the merchant desk. |

## How to evaluate

1. Start with a fresh database. Use the README, the site's links and the local delivery tools only. Finish the story as every actor. Try an empty search, an invalid submission, a role change and an expired or stale page.
2. Follow the domain change from a link to its route, handler, transaction and any later side effect. Record every fact the developer had to write twice and every illegal change the compiler allowed.
3. Compare the nine route inventories, including RSS, assets, callbacks and public/private views. Design a route grammar only after the implementations show which facts belong together.

## Earlier applications

The [regression fixtures](../../fixtures/README.md) keep the original packages and [their tests](regressions.md) in the workspace. The raw Backroom comparison is frozen. The new products use independent databases and never migrate a previous example's data.
