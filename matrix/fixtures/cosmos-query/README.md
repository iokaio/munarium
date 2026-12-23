# Cosmos query capture fixture

Run this fictional query contract through the pinned Linux Cosmos emulator:

```powershell
cargo test -p munarium-matrix-adapter-cosmos --test emulator -- --ignored --nocapture
```

The harness starts a uniquely named `--rm` container, creates an `orders`
container and fictional items, and executes [contract.yaml](contract.yaml)
through the query worker and a mock Server. It verifies the question, captures
twice with the current date as `as_of`, adds an item between captures, and
checks the sealed artifact and logical hashes. It also tests pagination, limits,
and the gateway's grouped-query response. The harness stops its container when
it finishes. A Docker Linux daemon and the pinned emulator image are required;
the test prints a skip reason if the daemon is unavailable.

The emulator harness exercises the production query capability, but does not
qualify an Azure deployment. The date predicate does not reconstruct a past
snapshot; backfill requires the contract to declare preserved history.
For grouped and cross-partition examples, see the
[Cosmos adapter guide](../../docs/adapters/cosmos.md).
