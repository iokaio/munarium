-- SPDX-License-Identifier: Apache-2.0
SELECT comparison.kind, comparison.outcome, COALESCE(comparison.reason, ''),
       comparison.k, comparison.overlap_at_k, comparison.top1_agrees,
       comparison.moved_positions
FROM inference_shadow_comparisons AS comparison
JOIN collections AS collection
  ON collection.tenant_id = comparison.tenant_id
 AND collection.id = comparison.collection_id
WHERE collection.tenant_id = 'lens-demo'
  AND collection.name = :'collection'
ORDER BY comparison.kind, comparison.recorded_at;
