<!-- SPDX-License-Identifier: Apache-2.0 -->
# Search Servers

One Server answers requests and opens the search indexes itself. That is the
default, and it needs none of the settings on this page. Separate the two if
the indexes need more memory and disk than the Servers that answer requests
should have, or if a restart of those Servers must not open the indexes again.

Both kinds run the same image:

- A **serving Server** answers REST, gRPC, MCP and the console. It decides who
  may search what, names the exact index and filter, and checks everything
  again before an answer leaves. It keeps no index files.
- A **search Server** holds the indexes on its own disk and in memory. It has
  no API, no console and no tokens. It answers only serving Servers, which show
  a certificate.

Every search Server holds all indexes that searches use. Run at least two, on
different machines and, where there are several, in different zones. Choose the
size so that one alone can answer all searches of the busiest time. If one
stops, the others answer.

## Requirements

- `MUNARIUM_RETRIEVAL_MODE=datastore` on both kinds, with the same database,
  source store and artifact store. See the [Datastore guide](../guides/datastore.md).
- A certificate authority of your own for these connections. Each search Server
  needs a certificate for the host name in `MUNARIUM_SEARCH_SERVERS`, and the
  serving Servers need one with the name in `MUNARIUM_SEARCH_CLIENT_NAME`. The
  name must be a subject alternative name. If a certificate limits its use, it
  must allow server authentication or client authentication respectively.
- The same release on both kinds. During an update, a serving Server asks the
  other search Servers if one does not know its protocol.

## Settings of a search Server

| Variable | Value |
|---|---|
| `MUNARIUM_SERVER_ROLE` | `search` |
| `MUNARIUM_SEARCH_ADDR` | Address of the listener. Default `0.0.0.0:50053` |
| `MUNARIUM_SEARCH_CLIENT_NAME` | Name in the certificate of the serving Servers, for example `munarium-serving.internal` |
| `MUNARIUM_SEARCH_CA_FILE` | The authority that issued the certificates of the serving Servers |
| `MUNARIUM_SEARCH_CERT_FILE`, `MUNARIUM_SEARCH_KEY_FILE` | Its own certificate chain and private key |
| `MUNARIUM_DATASTORE_LOCAL_ROOT` | A directory for this process alone, on a volume that stays. After a restart the files are checked and used again |
| `MUNARIUM_MAX_CONCURRENCY` | Searches at the same time. Above it the Server says that it is busy |

It builds no indexes, so `MUNARIUM_DATASTORE_BUILDER` has no effect on it. It
needs no API tokens, no `MUNARIUM_TLS` files and no published port except
the one for searches, which only serving Servers should reach. Use
`/readyz` and `/metrics` on `MUNARIUM_OPS_ADDR` (port 9090). It is ready when
all indexes that searches use are on its disk, checked and open.

## Settings of a serving Server

| Variable | Value |
|---|---|
| `MUNARIUM_SERVER_ROLE` | `serving` |
| `MUNARIUM_SEARCH_SERVERS` | One HTTPS origin for each search Server, separated by commas, for example `https://search-a:50053,https://search-b:50053`. Name each one. An address that stands for several of them hides which one failed |
| `MUNARIUM_SEARCH_CA_FILE` | The authority that issued the certificates of the search Servers |
| `MUNARIUM_SEARCH_CERT_FILE`, `MUNARIUM_SEARCH_KEY_FILE` | Its own certificate chain and private key |

It needs no `MUNARIUM_DATASTORE_LOCAL_ROOT`, unless it also builds indexes.

A process with a missing or wrong setting does not start, and the message names
the setting.

## Order of the start

1. Start the search Servers and wait until `/readyz` of each one is ready.
2. Start the serving Servers.

To return to combined Servers, remove `MUNARIUM_SERVER_ROLE` and the
`MUNARIUM_SEARCH_*` settings and give each Server a local directory. Nothing in
the database or in the artifact store has to change.

## How long a restart takes

Before a search Server is ready, it reads every index file on its disk once and
compares it with its manifest, one index after another. The time is the size of
the files divided by the speed at which one process reads and checks them. For
example, 1 TB takes 33 minutes at 500 MB per second. Measure your own speed:
restart one search Server, and divide the bytes in `l1` of its local directory
by the time until `/readyz` is ready. If there are no files yet, the time of
the download is added.

The other search Servers answer during that time, so restart only one at a
time and wait until it is ready. If it takes too long:

- Use a volume with a higher read throughput. The setting of a cloud volume is
  often far below what its machine can do.
- Run three search Servers instead of two, so that one can fail while another
  one is starting.

## Replace certificates

Replace the files in place. No restart is needed. Both sides read them again
for each new connection, and a serving Server makes new connections after five
minutes at the latest. To change the authority, first put the old and the new
one into both `MUNARIUM_SEARCH_CA_FILE` files, then replace the certificates,
then remove the old authority. Like the connection to the compute worker, a
set of files that does not match refuses connections until it does. It never
falls back to a connection without a certificate.

## If a search cannot be answered

A serving Server asks each search Server once. The one with the fewest open
searches comes first, and one that failed in the last five seconds comes last.

| What happened | Answer |
|---|---|
| A search Server is down or does not hold the index | The next one is asked |
| Every one that could answer has no free place | 503 [`overloaded`](../api/errors.md#problem-overloaded) with `Retry-After` |
| None holds the index, or none can be reached | 503 [`datastore-unavailable`](../api/errors.md#problem-datastore-unavailable) |
| The index was built without its table of documents and the request has a filter | 503 `datastore-unavailable`. The message names the build that is needed |

A search Server fetches indexes in the background, never for a single search.
An index that only an old session still uses is held as long as the
[required versions](../guides/datastore.md) of its collection include it.

A new version of an index can become active before every search Server holds it.
Until one of them has fetched it, its searches get `datastore-unavailable`. So
that a promotion waits for the search Servers, set `MUNARIUM_DEPLOYMENT_PLANE`
to a name of their own, such as `search`, and declare how many of them must
have the version open. See [Fleet gates](../guides/datastore.md#8-fleet-gates-operations-and-capacity).

If the client of a request goes away, the search Server stops before the next
part of the index. A question can have 8 MiB and an answer 256 MiB. Both count
in `MUNARIUM_REQUEST_MEMORY_BYTES` of the search Server. Query text and
passages are in no log. Both sides write the request ID.
