# Backup compatibility fixture

`empty-backup-v1.base64` is a base64-encoded age backup of an empty Pigeon
store, generated from commit `393befaee5139c70e9a9647a2e0511084dc598a3`.
It contains no accounts, passwords or user data. Its passphrase is the public
test string `synthetic fixture passphrase`.

To regenerate, open a fresh temporary `Store` using a generated `DbKey`, call
`backup::snapshot(store.connection())`, then `backup::write` with that
passphrase. Base64-encode the complete resulting file. The writer uses scrypt
log N=18. Keep this fixture fixed for compatibility testing, rather than
generating it during the test: the reader must accept existing backups even
when current machine load would produce a lower automatic decryption limit.

The `fixed_cost_backups_open_on_busy_devices` integration test can also run in
the repository's Linux development container with a low CPU quota to exercise
that condition. This is a correctness check, not a performance benchmark.
