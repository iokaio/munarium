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

Every search Server holds all indexes that searches use, unless you divide them
over [groups](#groups-of-search-servers). Run at least two, on different machines
and, where there are several, in different zones. Choose the size so that one
alone can answer all searches of the busiest time. If one stops, the others
answer.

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

`MUNARIUM_SERVER_ZONE` is optional. It names the zone, rack or data center. The
scale report warns if all search Servers name the same one.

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

With groups, `MUNARIUM_SEARCH_GROUPS` takes the place of
`MUNARIUM_SEARCH_SERVERS`. Both are set only while
[groups replace](#change-the-groups) search Servers that hold all indexes.

It needs no `MUNARIUM_DATASTORE_LOCAL_ROOT`, unless it also builds indexes.
The status, verification, binding and promotion of an index work without it.

A process with a missing or wrong setting does not start, and the message names
the setting.

## Groups of search Servers

If all indexes together are too large for the disk or the memory of one machine,
or if one search takes too long there, divide them. An index consists of
[parts](../guides/datastore.md#indexes-in-parts), and each part belongs to one
group. All search Servers of a group hold the same parts. A search asks every
group that holds parts of the index at the same time and merges the answers. The
hits, their scores and their order are the same as from one Server with all
parts.

Write one list and give the same text to every serving and every search Server:

```text
MUNARIUM_SEARCH_GROUPS="2027-02:
  a=https://search-a1:50053 zone-1, https://search-a2:50053 zone-2;
  b=https://search-b1:50053 zone-2, https://search-b2:50053 zone-3"
```

- First comes the name of the list, then a colon. Each group has a name, `=` and
  its search Servers, separated by commas. Semicolons separate the groups. The
  zone after an origin is optional.
- Give each group at least two search Servers, in different zones. A group with
  one search Server, or with all of them in one zone, is possible. The log at
  the start and the scale report then warn.
- A search Server also needs `MUNARIUM_SEARCH_GROUP` with the name of its group.
- The name of a group and the digest of a part decide where the part is. With
  more parts than groups, the groups get about the same number. A further group
  takes its share from all others, and the other parts stay where they are.

What to expect:

- Without an answer from one of the groups there is no result, because it would
  lack documents without saying so. The message names the group.
- A search makes two rounds of calls, one for the best passages and one for
  their texts. The first question with a word makes one more, for the number of
  passages that have the word. A serving Server keeps these numbers for the next
  questions, in at most `MUNARIUM_SEARCH_FIGURES_BYTES` (64 MiB).
- An index whose parts are all in one group needs one call.
- A large collection needs parts to be divided. `MUNARIUM_DATASTORE_PART_PASSAGES`
  sets their largest size, and `off` prevents them.
- The results were compared with those of one Server on small indexes. How fast
  groups answer, and how long a new one fetches its parts, has not been measured
  on a large installation.
- Each search Server reads the list of parts of every index from the artifact
  store when it starts, also if the files on its disk can be used again.

A serving Server and a search Server with different lists never work together,
also if the lists have the same name. Each list has a digest of its groups,
origins and zones, and a search Server refuses a question with another one. Give
a changed list a new name. The scale report warns if two different lists with
the same name are in use.

### When to add a group

`GET /v1/reports/scale` shows for each group, under `search_servers.groups`, the
bytes on its fullest disk, its largest part and the free bytes on the disk with
the least room. A new version of an index stays beside the old one for a while,
so add a group before the free space is less than the largest index needs for
each group. If searches wait for free places, add search Servers to the groups.

An index whose parts are all in one group does not become faster with more
groups. Look at the largest part: if it is most of an index, set
`MUNARIUM_DATASTORE_PART_PASSAGES` lower. It counts for parts that are built
from then on.

### Change the groups

Searches go on while the groups change, and every one is complete.

1. Start the search Servers of the new groups with the new list in
   `MUNARIUM_SEARCH_GROUPS` and the present one in
   `MUNARIUM_SEARCH_GROUPS_BEFORE`.
2. Set the same two lists on every other search Server, one at a time, and wait
   until each is ready again. It then holds its parts of both lists, so its disk
   needs room for them.
3. Set both lists on the serving Servers. Each one sends its searches to the
   groups of the present list, and asks each search Server that the new list
   names every 15 seconds whether it is ready. As soon as every part is open on
   two of them, or on the only one that the list names, it sends its searches to
   the new groups and writes that to its log. A missing name in a certificate or
   a closed port also holds the change up. If a new group has no answer later,
   it asks the groups before.
4. Wait until the scale report of every serving Server says that the groups of
   the new list have every part open. Then remove `MUNARIUM_SEARCH_GROUPS_BEFORE`, first from the serving
   Servers and then from the search Servers, and stop those that are in no group
   of the new list. A search Server deletes files that it no longer needs after
   about an hour.

The order of steps 2 and 3 is free. A new version of an index that comes during
the change waits until the running search Servers have their parts of it open for
both lists.

To replace search Servers that hold all indexes, start new ones with groups and
without `MUNARIUM_SEARCH_GROUPS_BEFORE`. On the serving Servers leave
`MUNARIUM_SEARCH_SERVERS` as it is and add `MUNARIUM_SEARCH_GROUPS`. When the
report says so, remove `MUNARIUM_SEARCH_SERVERS` and stop the old ones. A list
with a single group is the way back: its search Servers hold everything.

## Order of the start

1. Start the search Servers and wait until `/readyz` of each one is ready.
2. Start the serving Servers.

A serving Server that starts is not ready until every listed search Server of
each group with a live one has answered it on the search port, with the
certificates of both sides; search Servers that hold every index count as one
group. A network can refuse a new pod there for some seconds, and each search
Server separately, so one answer in a group is not enough. Meanwhile `/readyz`
on port 9090 names the groups that it waits for. After 60 seconds it is ready
in any case, and its log warns about each search Server that did not answer and
gives the class of the error, so look there for a wrong certificate. Its log
also says how long it waited. A group without a live search Server does not
hold it back.

The cost: while one of those search Servers is down, a serving Server that
starts is ready only after the 60 seconds. A probe that keeps a starting Server
alive must allow more than that. The startup probe of the chart asks
`/healthz`, which this wait does not hold.

It waits only when it starts. A search Server or a connection that is lost
later does not make it unready. If a search needs a search Server that cannot
be reached, and no other of its group can take its place, it gets 503
`datastore-unavailable` and can be repeated.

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

## New versions of an index

A new version becomes active only when every search Server that is running has
it open. With groups, each one needs only its own parts. Until then the version in use answers. This also applies if a combined
Server of the same environment activates it, so that you can change from
combined to separate Servers one by one.

- The activation answers `"activated": false, "waits": true`. A runbook step
  `cutover` is done and shows `waits` instead of `activated`. Neither is an
  error: the version becomes active by itself, usually within 15 seconds after
  the last search Server has opened it.
- If nobody runs, the version waits for the first one that does.
- If fewer run than `MUNARIUM_SEARCH_SERVERS` names, the version becomes active
  without the others. The log and the scale report warn. A search Server counts
  as running until it has not reported for two minutes.
- Another activation of the same collection replaces the one that waits. If a
  different version became active meanwhile, the wait ends without a change.
- If the version can no longer become active, for example because its index files
  are blocked as damaged, the wait ends. The scale report and the Health page show
  the reason in `ended_because` until the next activation of the collection. The
  version in use keeps answering. Correct the cause and activate it again.
- A version that waits is fetched before all other indexes, also on a search
  Server that is still fetching its first ones.
- A promotion, the enrollment of semantic search and its rollback do not wait
  in the background. The first call is refused and has the search Servers open
  the index. Send it again after a minute, and again until it is accepted.

To bring a new version of a collection into use that is served from the
datastore:

1. Build it: `POST /v1/index-build-jobs` with `"kind": "direct"`, or
   `"kind": "semantic"` for a collection with learned vectors. Wait until the
   job has `succeeded`. Nothing opens the new version yet.
2. Promote it with `POST /v1/index-artifacts/{index_version_id}/promote` until
   it is accepted. A console approval that is refused for this stays open; the
   second operator approves it again after a minute.
3. Without learned vectors, call
   `POST /v1/collections/{id}/activate-index`. With learned vectors, call
   `POST /v1/collections/{id}/inference/rollback` if the collection is
   enrolled, then `.../inference/enroll`, each until it is accepted. Between
   the two, the earlier version without learned vectors answers.

A runbook step `cutover` fails for a version that has not been promoted.
Promote it and then activate it.

A version whose promotion was asked for stays open on the search Servers and
is listed with the versions that wait, until it becomes active. If you give it
up, it stays until another version of the collection is promoted or becomes
active.

`GET /v1/reports/scale` and the Health page of the console list the search
Servers, their groups and zones, and the versions that wait.

## Update Munarium

Update the search Servers first, one at a time. Continue with the next one when
`/readyz` is ready again. Then update the serving Servers. A new version of an
index waits while a search Server restarts.

## Without Kubernetes

Two machines with a container runtime are enough for the search Servers. Put
them in different racks, rooms or data centers, as far as you have them.

1. Give each machine a fixed DNS name, a local disk with room for all indexes
   and a certificate for that name.
2. Run one container on each, with the settings above. Mount the disk at a path
   for `MUNARIUM_DATASTORE_LOCAL_ROOT`, set `MUNARIUM_INSTANCE_ID` to the name
   of the machine, and set `MUNARIUM_SERVER_ZONE` to its rack, room or data
   center. Let the runtime restart the container after a failure and after a
   restart of the machine.
3. Allow connections to port 50053 only from the serving Servers, and to port
   9090 only from your monitoring.
4. Put both addresses into `MUNARIUM_SEARCH_SERVERS` of the serving Servers. No
   load balancer stands between them: a serving Server chooses itself, and it
   asks the other one if the first fails.
5. Watch `/readyz` on port 9090 of each one. Munarium does not replace a lost
   machine. Set up a new one with the same name. It fetches the indexes again
   and then takes part by itself.

With [Kubernetes](../../deploy/helm/munarium/README.md#search-servers), the
chart does this. It leaves port 9090 open inside the cluster, as for the other
Servers, because it cannot know where your monitoring runs. Add a network policy
if you want to limit it.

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
| None holds the index, or none can be reached. With groups: none of one group | 503 [`datastore-unavailable`](../api/errors.md#problem-datastore-unavailable) |
| The index was built without its table of documents and the request has a filter | 503 `datastore-unavailable`. The message names the build that is needed |

A search Server fetches indexes in the background, never for a single search.
An index that only an old session still uses is held as long as the
[required versions](../guides/datastore.md) of its collection include it.

If the client of a request goes away, the search Server stops before the next
part of the index. A question can have 8 MiB and an answer 256 MiB. Both count
in `MUNARIUM_REQUEST_MEMORY_BYTES` of the search Server. Query text and
passages are in no log. Both sides write the request ID.
