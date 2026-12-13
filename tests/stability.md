# Soli 3.5.x stability checks

## Commit recovery

Run `python3 -B scripts/test_transaction_recovery.py /absolute/path/to/soli` with
SoliDB 3.8.0 on PATH. The script starts its own authenticated loopback database
in a temporary directory. Its Soli fixture lives under scripts/fixtures so normal
test discovery cannot execute it against a different database.

- Validation fails after staging a notification. The application raises on
  validation errors to roll back the entire transaction.
- Two serializable transactions read an absent key and an existing key,
  respectively. A second client inserts or updates that key. Both commits
  must return 409. SoliDB 2.14.0 accepted both in the same experiment.
- The proxy replaces the third commit response with a 504 after a real success.
  The client must report an uncertain result and run neither a second attempt
  nor a success callback. A separate control commit runs its own callback once.
- Two process restarts reuse the data directory. Each read must find exactly
  one order and one notification, plus both external writes. The first recovery
  stops after delivery. A test recipient deduplicates by operation ID on the
  second recovery, when the worker records acknowledgement.

This uses HTTP and orderly database restarts. It does not simulate power loss
or guarantee delivery semantics for a mail provider.
