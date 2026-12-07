# Post-denial collection rebuilds

**Decision date:** 7 December 2026

**Status:** Accepted by the Server maintainer for 1.5.3

Source denial made every index of a bound collection unavailable and prevented
the collection from rebuilding. When Matrix denied a path after a folder
deletion, operators had to create a replacement collection by hand to search
the remaining files. The integration lab recorded both the search refusal and
the failed build. [Integration lab record](../../../docs/lab/integration/RECORDED-RUN.md)

Server 1.5.3 allows builds to omit denied paths from prefix and media-type
expansions. The new version records each excluded path and its tenant-local
retention record ID. Activation restores search over the permitted corpus,
including an empty corpus if every match was denied. The new index, vocabulary
and caches use permitted sources only.

Until cutover, the affected collection continues to return `source-denied`.
A version built with a now-denied source remains unavailable through historical
pins, cache reads, export and rollback. Explicit bindings still cause builds to
return `source-denied`. Source denial remains permanent, and the original
bindings continue to count toward shared ownership and cleanup. [Source retention](../ops/source-retention.md)
