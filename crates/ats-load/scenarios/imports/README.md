# The import scenario

ADR 0024, "Budgets", and the migration importer spec, §9 S2 criterion 11.

## Dataset and load

- An empty business unit with one open job (`seed.sql`).
- A CSV file of 50,000 rows: a name, an email address and the job. No real person.
- One person imports it through REST with a session, because no API key holds `imports.manage`:
  upload, mapping, dry run, confirmation, commit. Then the same file again, up to its preview.
- The API runs its own workers, with local object storage in a temporary directory.

## What is judged

Each step runs once, so the report's percentiles are the one measured time.

| Operation | Measured |
| :--- | :--- |
| `dry_run` | From the mapping's answer until the batch is `previewed`, the wait in the queue included |
| `commit` | From the confirmation's answer until the batch is `completed` |
| `write_transaction` | The longest open transaction that wrote a batch, its rows or a candidate, sampled every 100 ms |
| `dry_run_again` | `dry_run` of the same file, now that every row exists |

The run also fails when the unit does not end with 50,000 candidates and applications, or when the
second preview would create a row. `--operations`, `--sessions` and `--seed` change nothing.
