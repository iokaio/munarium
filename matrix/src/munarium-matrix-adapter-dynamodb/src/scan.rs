// SPDX-License-Identifier: Apache-2.0
use crate::{
    transport::{CallError, Operation},
    value::{decimal, timestamp_text, Item},
    Attribute, AttributeKind, DynamoAdapter,
};
use munarium_matrix_adapter::{Limits, ReadMode, RecordBatch, Result, SourceRecord, Watermark};
use munarium_matrix_core::{
    checkpoint::{Checkpoint, SyncMode},
    ColumnType, Refusal, Value,
};
use munarium_matrix_types::contract::ChangeKind;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value as Json};
use sha2::{Digest, Sha256};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
use tokio::task::JoinSet;

const MAX_PAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_CURSOR_BYTES: usize = 64 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Page {
    #[serde(default)]
    items: Vec<Item>,
    count: Option<u64>,
    scanned_count: Option<u64>,
    last_evaluated_key: Option<Item>,
    consumed_capacity: Option<ConsumedCapacity>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ConsumedCapacity {
    capacity_units: Option<f64>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Segment {
    done: bool,
    key: Item,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Position {
    scope: String,
    segments: Vec<Segment>,
    high: Option<Boundary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pass_boundary: Option<Boundary>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Boundary {
    wm: String,
    tie: Option<String>,
}

struct Filter<'a> {
    spec: Watermark<'a>,
    attribute: &'a Attribute,
    tie: Option<&'a Attribute>,
}

impl DynamoAdapter {
    pub(crate) async fn scan(
        &self,
        checkpoint: &Checkpoint,
        read: ReadMode<'_>,
        limits: Limits,
    ) -> Result<RecordBatch> {
        if !matches!(read.mode, SyncMode::Snapshot | SyncMode::Watermark) {
            return Err(Refusal::not_covered(
                "DynamoDB implements snapshot and watermark Scan only",
            ));
        }
        if read.mode == SyncMode::Snapshot && read.watermark.is_some() {
            return Err(Refusal::not_covered(
                "DynamoDB snapshot mode does not accept a watermark declaration",
            ));
        }
        if checkpoint.source_id != self.config.source_id || checkpoint.entity != self.config.table {
            return Err(Refusal::checkpoint_gap(
                "DynamoDB checkpoint belongs to another source or table",
            ));
        }
        if checkpoint
            .schema_fingerprint
            .as_ref()
            .is_some_and(|old| old != &self.fingerprint.fingerprint)
        {
            return Err(Refusal::schema_drift(
                "DynamoDB checkpoint projection has changed",
            ));
        }
        let pass_started = chrono::Utc::now();
        let filter = Watermark::resolve(read.mode, read.watermark)?
            .map(|spec| Filter::new(spec, &self.config.projection))
            .transpose()?;
        let pass_boundary = match filter.as_ref() {
            Some(filter) if filter.is_timestamp() => Some(Boundary {
                wm: timestamp_text(
                    pass_started
                        - chrono::TimeDelta::seconds(i64::from(
                            self.config.watermark_lookback_seconds,
                        )),
                ),
                tie: None,
            }),
            Some(_) if !self.config.allow_max_observed_watermark => {
                return Err(Refusal::not_covered("non-timestamp DynamoDB watermarks require connection.allowMaxObservedWatermark"));
            }
            _ => None,
        };
        let lower = match (&checkpoint.watermark, &checkpoint.tie_break, &filter) {
            (None, None, _) => None,
            (Some(wm), tie, Some(filter)) => {
                let boundary = Boundary {
                    wm: wm.clone(),
                    tie: tie.clone(),
                };
                filter.check_boundary(&boundary)?;
                Some(boundary)
            }
            _ => {
                return Err(Refusal::checkpoint_gap(
                    "DynamoDB checkpoint has an incompatible watermark",
                ))
            }
        };
        let description = self.describe().await?;
        let filter_scope = filter.as_ref().map(|f| {
            (
                f.spec.column,
                f.spec.tie_break,
                f.spec.inclusive,
                f.is_timestamp()
                    .then_some(self.config.watermark_lookback_seconds),
            )
        });
        let scope = serde_json::to_vec(&(
            "dynamodb-scan@1",
            &self.config.region,
            &self.config.table,
            &description.table_id,
            &description.creation_date_time,
            &self.fingerprint.fingerprint,
            self.config.consistent_read,
            self.config.segments,
            read.mode,
            filter_scope,
            &lower,
            &checkpoint.version,
        ))
        .map_err(|_| Refusal::checkpoint_gap("could not encode DynamoDB checkpoint scope"))?;
        let scope = hex::encode(Sha256::digest(scope));
        let mut position = self.position(checkpoint, scope, filter.as_ref(), pass_boundary)?;
        let active = position
            .segments
            .iter()
            .enumerate()
            .filter(|(_, segment)| !segment.done)
            .take(usize::try_from(limits.max_rows).unwrap_or(usize::MAX))
            .collect::<Vec<_>>();
        if active.is_empty() {
            return Err(Refusal::checkpoint_gap(
                "DynamoDB checkpoint contains no remaining segment",
            ));
        }
        let credentials = self.transport.credentials().await?;
        let base_request = self.scan_request(filter.as_ref(), lower.as_ref());
        let filtered = base_request.get("FilterExpression").is_some();
        let page_limit = (limits.max_rows / active.len() as u64).min(i32::MAX as u64);
        let bytes_limit = usize::try_from(limits.max_bytes).unwrap_or(usize::MAX);

        // Each task owns its request and uses the same pooled HTTP client.
        let mut tasks = JoinSet::new();
        for (index, segment) in active {
            let mut request = base_request.clone();
            if self.config.segments > 1 {
                request["Segment"] = json!(index);
                request["TotalSegments"] = json!(self.config.segments);
            }
            if !segment.key.is_empty() {
                request["ExclusiveStartKey"] = json!(segment.key);
            }
            let call = self.transport.clone();
            let credentials = credentials.clone();
            let table = self.config.table.clone();
            let cached_table = self.table.clone();
            let description = description.clone();
            tasks.spawn(async move {
                let mut limit = page_limit;
                loop {
                    request["Limit"] = json!(limit);
                    match call.call::<Page>(Operation::Scan, &request, &credentials, bytes_limit.min(MAX_PAGE_BYTES)).await {
                        Ok((page, bytes)) => return Ok((index, page, bytes, limit)),
                        Err(CallError::Refused(error)) if error.code == "result_too_large" && limit > 1 => {
                            limit /= 2;
                        }
                        Err(CallError::Refused(error)) if error.code == "result_too_large" => return Err(Refusal::result_too_large(format!(
                            "DynamoDB table '{table}' returned a single-item Scan page over the byte limit (segment {index})"
                        ))),
                        Err(error) => {
                            if matches!(error, CallError::TableNotFound(_)) {
                                let mut cached = cached_table.lock().await;
                                // Another scan may already have refreshed this description.
                                if cached.as_ref().is_some_and(|table| Arc::ptr_eq(table, &description)) {
                                    *cached = None;
                                }
                            }
                            return Err(error.into());
                        }
                    }
                }
            });
        }
        let mut pages = BTreeMap::new();
        while let Some(page) = tasks.join_next().await {
            let (index, page, bytes, limit) =
                page.map_err(|_| Refusal::partial_result("DynamoDB segment task failed"))??;
            if let Some(units) = page
                .consumed_capacity
                .as_ref()
                .and_then(|capacity| capacity.capacity_units)
            {
                tracing::debug!(
                    segment = index,
                    capacity_units = units,
                    "DynamoDB Scan consumed capacity"
                );
            }
            pages.insert(index, (page, bytes, limit));
        }
        let mut excluded = 0u64;
        let mut records = Vec::new();
        let mut keys = BTreeSet::new();
        let mut remaining_bytes = bytes_limit;
        for (index, (page, bytes, limit)) in pages {
            // Accept a deterministic prefix of pages that fits. A deferred
            // segment keeps its original key and consumes no checkpoint budget.
            let Ok(remaining) = charge_page(remaining_bytes, bytes) else {
                break;
            };
            remaining_bytes = remaining;
            let segment = &mut position.segments[index];
            let count = page.items.len() as u64;
            let scanned = match page.scanned_count {
                Some(scanned) => scanned,
                None if !filtered => count,
                None => {
                    return Err(Refusal::partial_result(
                        "DynamoDB filtered Scan omitted the evaluated row count",
                    ));
                }
            };
            if page.count.is_some_and(|reported| reported != count)
                || count > scanned
                || (!filtered && count != scanned)
                || scanned > limit
            {
                return Err(Refusal::partial_result(
                    "DynamoDB returned inconsistent Scan counts",
                ));
            }
            excluded += scanned - count;
            let next_key = page.last_evaluated_key.unwrap_or_default();
            // AWS owns the key values. Matrix owns the checkpoint scope and
            // must detect a cursor that stops making progress.
            if !next_key.is_empty() && next_key == segment.key {
                return Err(Refusal::checkpoint_gap(
                    "DynamoDB Scan returned the same cursor twice",
                ));
            }
            segment.done = next_key.is_empty();
            segment.key = next_key;
            for item in page.items {
                let record = self.record(&item)?;
                if !keys.insert(record.row_key.clone()) {
                    return Err(Refusal::partial_result(
                        "DynamoDB Scan repeated a row key in the batch",
                    ));
                }
                if let Some(filter) = &filter {
                    let boundary = filter.observe(&record.cells, &self.config.projection)?;
                    if let Some(lower) = &lower {
                        let cmp = filter.compare(&boundary, lower)?;
                        if cmp.is_lt() || (cmp.is_eq() && !filter.spec.inclusive) {
                            return Err(Refusal::partial_result(
                                "DynamoDB returned a row outside the declared watermark filter",
                            ));
                        }
                    }
                    if !filter.is_timestamp()
                        && match &position.high {
                            Some(high) => filter.compare(&boundary, high)?.is_gt(),
                            None => true,
                        }
                    {
                        position.high = Some(boundary);
                    }
                }
                records.push(record);
            }
        }
        let mut next = checkpoint.clone();
        next.schema_fingerprint = Some(self.fingerprint.fingerprint.clone());
        if position.segments.iter().all(|segment| segment.done) {
            next.event_position = None;
            if let Some(high) = position.pass_boundary.or(position.high) {
                next.watermark = Some(high.wm);
                next.tie_break = high.tie;
            }
        } else {
            let cursor = serde_json::to_string(&position).map_err(|_| {
                Refusal::checkpoint_gap("could not encode the DynamoDB Scan cursor")
            })?;
            if cursor.len() > MAX_CURSOR_BYTES {
                return Err(Refusal::checkpoint_gap(
                    "DynamoDB Scan cursor exceeds the 64 KiB limit",
                ));
            }
            next.event_position = Some(cursor);
        }
        // One batch may be just a fragment of a checkpointed scan.
        let whole_pass = checkpoint.event_position.is_none() && next.event_position.is_none();
        self.transport
            .metrics
            .pass(whole_pass.then_some((bytes_limit - remaining_bytes) as u64));
        Ok(RecordBatch {
            records,
            columns: self
                .config
                .projection
                .iter()
                .map(|attr| attr.column.clone())
                .collect(),
            next_checkpoint: Some(next),
            excluded,
            snapshot_marker: None,
        })
    }

    fn position(
        &self,
        checkpoint: &Checkpoint,
        scope: String,
        filter: Option<&Filter<'_>>,
        pass_boundary: Option<Boundary>,
    ) -> Result<Position> {
        let Some(raw) = &checkpoint.event_position else {
            return Ok(Position {
                scope,
                high: None,
                pass_boundary,
                segments: (0..self.config.segments)
                    .map(|_| Segment::default())
                    .collect(),
            });
        };
        let position: Position = serde_json::from_str(raw)
            .map_err(|_| Refusal::checkpoint_gap("invalid DynamoDB Scan cursor"))?;
        if position.scope != scope || position.segments.len() != usize::from(self.config.segments) {
            return Err(Refusal::checkpoint_gap(
                "DynamoDB Scan cursor scope or segment count has changed",
            ));
        }
        for segment in &position.segments {
            if segment.done && !segment.key.is_empty() {
                return Err(Refusal::checkpoint_gap(
                    "completed DynamoDB segment has a cursor",
                ));
            }
        }
        if let Some(high) = &position.high {
            filter
                .ok_or_else(|| {
                    Refusal::checkpoint_gap("unexpected DynamoDB watermark in snapshot cursor")
                })?
                .check_boundary(high)?;
        }
        match (&position.pass_boundary, filter) {
            (Some(boundary), Some(filter)) if filter.is_timestamp() => {
                filter.check_boundary(boundary)?
            }
            (None, _) if pass_boundary.is_none() => {}
            _ => {
                return Err(Refusal::checkpoint_gap(
                    "DynamoDB Scan pass has no compatible timestamp boundary",
                ))
            }
        }
        Ok(position)
    }

    fn scan_request(&self, filter: Option<&Filter<'_>>, lower: Option<&Boundary>) -> Json {
        let (aliases, names): (Vec<_>, Map<_, _>) = self
            .config
            .projection
            .iter()
            .enumerate()
            .map(|(i, attr)| {
                let alias = format!("#p{i}");
                (alias.clone(), (alias, json!(attr.column.name)))
            })
            .unzip();
        let mut request = json!({
            "TableName": self.config.table, "ConsistentRead": self.config.consistent_read,
            "ProjectionExpression": self.projection_expression, "ExpressionAttributeNames": names,
            "ReturnConsumedCapacity": "TOTAL",
        });
        if let (Some(filter), Some(lower)) = (filter, lower) {
            let alias = |name: &str| {
                let index = self
                    .config
                    .projection
                    .iter()
                    .position(|attr| attr.column.name == name)
                    .expect("validated filter projection");
                &aliases[index]
            };
            let wm = alias(filter.spec.column);
            let mut values = json!({
                ":wm": filter.wire(filter.attribute, &lower.wm),
                ":wm_type": {"S": filter.attribute.kind.tag()},
            });
            // Return missing/wrong tags to the adapter so they refuse by name
            // instead of disappearing as a server-side comparison mismatch.
            let comparison = if let (Some(tie), Some(tie_value)) = (filter.tie, &lower.tie) {
                let tie_alias = alias(&tie.column.name);
                values[":tie"] = filter.wire(tie, tie_value);
                values[":tie_type"] = json!({"S": tie.kind.tag()});
                format!("({wm} > :wm OR ({wm} = :wm AND {tie_alias} {} :tie)) OR NOT attribute_type({tie_alias}, :tie_type)", filter.spec.cmp())
            } else {
                format!("{wm} {} :wm", filter.spec.cmp())
            };
            request["FilterExpression"] = json!(format!(
                "({comparison}) OR NOT attribute_type({wm}, :wm_type)"
            ));
            request["ExpressionAttributeValues"] = values;
        }
        request
    }

    fn record(&self, item: &Item) -> Result<SourceRecord> {
        let cells = self
            .config
            .projection
            .iter()
            .map(|attr| attr.decode(item))
            .collect::<Result<Vec<_>>>()?;
        let key = self
            .config
            .key
            .iter()
            .map(|name| {
                let index = self
                    .config
                    .projection
                    .iter()
                    .position(|attr| attr.column.name == *name)
                    .expect("validated key projection");
                cells[index]
                    .canonical_text()
                    .expect("non-null key projection")
            })
            .collect::<Vec<_>>();
        let row_key = serde_json::to_string(&key).map_err(|_| {
            Refusal::result_not_identifiable("DynamoDB row key could not be encoded")
        })?;
        Ok(SourceRecord {
            cells,
            row_key,
            event_position: None,
            change_kind: ChangeKind::Snapshot,
        })
    }
}

fn charge_page(remaining_bytes: usize, page_bytes: usize) -> Result<usize> {
    remaining_bytes.checked_sub(page_bytes).ok_or_else(|| {
        Refusal::result_too_large("DynamoDB segment responses exceed the batch byte limit")
    })
}

#[cfg(test)]
#[test]
fn combined_page_charge_refuses_over_budget() {
    let remaining = charge_page(200, 120).unwrap();
    assert_eq!(
        charge_page(remaining, 120).unwrap_err().code,
        "result_too_large"
    );
    assert_eq!(charge_page(remaining, 80).unwrap(), 0);
}

impl<'a> Filter<'a> {
    fn new(spec: Watermark<'a>, projection: &'a [Attribute]) -> Result<Self> {
        let lookup = |name: &str| {
            projection
                .iter()
                .find(|attr| {
                    attr.column.name == name
                        && !attr.column.nullable
                        && matches!(attr.kind, AttributeKind::S | AttributeKind::N)
                })
                .ok_or_else(|| {
                    Refusal::not_covered(format!(
            "DynamoDB watermark attribute '{name}' must be a projected, non-null S or N"
        ))
                })
        };
        if spec.tie_break == Some(spec.column) {
            return Err(Refusal::not_covered(
                "DynamoDB watermark and tie break must use different attributes",
            ));
        }
        let filter = Self {
            attribute: lookup(spec.column)?,
            tie: spec.tie_break.map(lookup).transpose()?,
            spec,
        };
        if filter.is_timestamp() && (!spec.inclusive || filter.tie.is_some()) {
            return Err(Refusal::not_covered(
                "DynamoDB timestamp watermarks require an inclusive boundary without a tie break",
            ));
        }
        Ok(filter)
    }

    fn is_timestamp(&self) -> bool {
        self.attribute.column.ty == ColumnType::TimestampTz
    }

    fn wire(&self, attribute: &Attribute, value: &str) -> Json {
        json!({attribute.kind.tag(): value})
    }

    fn check_boundary(&self, boundary: &Boundary) -> Result<()> {
        self.attribute
            .decode(&Item::from([(
                self.spec.column.into(),
                self.wire(self.attribute, &boundary.wm),
            )]))
            .map_err(|_| Refusal::checkpoint_gap("invalid DynamoDB checkpoint watermark value"))?;
        match (self.tie, &boundary.tie) {
            (None, None) => Ok(()),
            (Some(attribute), Some(value)) => attribute
                .decode(&Item::from([(
                    attribute.column.name.clone(),
                    self.wire(attribute, value),
                )]))
                .map(|_| ())
                .map_err(|_| {
                    Refusal::checkpoint_gap("invalid DynamoDB checkpoint tie break value")
                }),
            _ => Err(Refusal::checkpoint_gap(
                "DynamoDB checkpoint tie break differs from the declaration",
            )),
        }
    }

    fn observe(&self, cells: &[Value], projection: &[Attribute]) -> Result<Boundary> {
        let find = |name: &str| {
            projection
                .iter()
                .position(|attr| attr.column.name == name)
                .and_then(|i| cells[i].canonical_text())
                .ok_or_else(|| {
                    Refusal::schema_drift(format!("missing DynamoDB watermark attribute '{name}'"))
                })
        };
        Ok(Boundary {
            wm: find(self.spec.column)?,
            tie: self.spec.tie_break.map(find).transpose()?,
        })
    }

    fn compare(&self, a: &Boundary, b: &Boundary) -> Result<Ordering> {
        let compare = |attribute: &Attribute, a: &str, b: &str| {
            match attribute.kind {
                AttributeKind::S => Some(a.cmp(b)),
                AttributeKind::N => decimal(a).zip(decimal(b)).map(|(a, b)| a.cmp(&b)),
                _ => None,
            }
            .ok_or_else(|| {
                Refusal::checkpoint_gap("DynamoDB checkpoint watermark cannot be compared exactly")
            })
        };
        let primary = compare(self.attribute, &a.wm, &b.wm)?;
        match (primary, self.tie, &a.tie, &b.tie) {
            (Ordering::Equal, Some(attr), Some(a), Some(b)) => compare(attr, a, b),
            _ => Ok(primary),
        }
    }
}
