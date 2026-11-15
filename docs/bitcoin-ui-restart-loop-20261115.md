# Bitcoin UI lifecycle correction

An installed Bitcoin node could enter a UI restart loop when its persisted uninstall decision contained `bitcoin-ui`. Ordinary recovery stopped the unwanted UI, while companion recovery saw the Bitcoin backend and recreated its UI repeatedly.

Companion recovery now reads lifecycle decisions from the configured data directory before provisioning or restoring a UI. It honors both manifest and container aliases for stop and uninstall decisions, deduplicates shared companions, and refuses recovery when decision files are malformed or unreadable. Explicit restoration clears only the selected UI decision. Bitcoin, wallet data and unrelated app decisions remain intact.

The repair of an affected installed node and the preventive release patch are separate acceptance boundaries. Live repair evidence and access details are retained privately. Do not infer deployment of the preventive patch from a repaired node.

Before releasing the preventive patch, test the built candidate on a disposable node with Bitcoin installed and its UI deliberately removed. Repeated recovery cycles and a manager restart must preserve the removal decision. Then explicitly restore the UI and verify stable HTTP service, denial of unauthenticated RPC, and unchanged Bitcoin runtime identity and data. Retain the earlier source regression evidence separately from this artifact acceptance.
