`tracker` is a small issue tracker that serves one organisation per deployment. Make it multi-tenant.

- `App(data_dir, clock)` stays the entry point. `app.tenant(name)` returns an object with every method the
  `App` has today (all the ones bound in `App.__init__`) except `run_jobs`. Tenant names match
  `[a-z0-9-]+`; calling `tenant` again with a name gives access to the same data.
- A tenant behaves exactly as if it had a private deployment of today's program to itself: same return
  values (ids, issue references, invoice numbers and so on), same errors, same limits, same files' contents,
  whatever other tenants do. Nothing done in one tenant is visible in or has any effect on another.
- All tenants share one database, `data_dir/app.db`, and one job queue. The database has the same tables,
  indexes, triggers and views however many tenants there are. `app.run_jobs(limit=None)` runs
  queued jobs of all tenants and returns `(tenant, job_id, kind, result)` tuples, where `job_id` is the id
  the job has within its tenant. Untried jobs run in the order they were queued, whichever tenant they
  belong to; the existing retry rules apply.
- An existing `app.db` written by today's program must keep working: opening it upgrades it in place, and its
  data becomes the tenant `default`, which carries on exactly where the old deployment left off (ids and
  numbers included). Queued jobs survive the upgrade.
- Methods of `App` other than `tenant`, `run_jobs` and `close` may go away.

`test_app.py` is a smoke test (`python3 test_app.py`). Standard library only.
