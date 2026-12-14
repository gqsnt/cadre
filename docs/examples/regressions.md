# Regression inventory

The reference run on the original packages at `2f6a521` with PostgreSQL required passed 618 tests with seven ignored. Eighty passing tests belong to the three outgoing application packages. The seven passing tests of the separately frozen raw comparison stay in place. Counts below describe the starting point. Each behavior still needs coverage if a fixture is retired.

| Original suite | Passed | What must remain observable |
|---|---:|---|
| Starter · starter | 3 | CLI description, SQLite migration, form, flash and JSON through real HTTP, drift detection and embedded migration completeness |
| Backroom · dx_budget | 1 | Facade-only dependencies, typed handler inputs and declarations, clock and registration conventions |
| Backroom · vertical_slice | 40 | Two mounts with correct generated links, guest and session forms, CSRF, safe redirects, SQLite writer contention, concurrent revocation, subsecond session rotation, delegated jobs, cursors, expiry, outbox atomicity, production configuration and supervisor drain |
| Dispatch · library and doctests | 10 | Internal services stay private, typed job production and domain invariants |
| Dispatch · http | 5 | Alternate mount prefix, signed labels, actor and tenant scoped API receipts, replay after state change, HTTP extension observations |
| Dispatch · jobs_and_cli | 11 | Job payload compatibility, limit groups, missed ticks, delivery deadlines, narrow worker boot, scoped commands and model inventory |
| Dispatch · postgres_18 | 3 | Production boot on two targets, filtered update counts and migration completeness |
| Dispatch · wave_one | 7 | Device context through rotation, current membership at delivery, typed settings and migration from another working directory |

## Retirement criteria

A similar feature name is insufficient. A replacement test must exercise the same interface, transaction and failure outcome. In particular, a normal cancellation is different from revocation between inspection and write. A successful refund is different from replay after authority was lost. Keep standalone regression fixtures for scenarios that no longer belong in the new domains. Preserve original package fixtures during the transition so the suite can run against both generations.

Review the paths used by source-budget checks, Cargo's binary discovery, README links and discovery tooling before moving packages. Rerun the complete workspace, check all nine sites with clean data and compare the frozen directory against main.
