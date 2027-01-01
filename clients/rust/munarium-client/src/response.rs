// SPDX-License-Identifier: Apache-2.0
//! Compatibility for the typed ledger responses. Keep request DTOs and raw
//! Server API JSON strict or lossless respectively, including opaque evidence.
use crate::dto;
#[cfg(feature = "rest")]
use serde::{Deserialize, Deserializer};
use serde_json::Value;

fn fallback<T: serde::de::DeserializeOwned>(object: &mut Value, key: &str, default: &str) {
    let Some(label @ Value::String(_)) = object.get_mut(key) else {
        return;
    };
    if T::deserialize(&*label).is_err() {
        *label = Value::from(default);
    }
}

fn finding(value: &mut Value) {
    fallback::<dto::SeverityDto>(value, "severity", "block");
}

pub(crate) fn problem_findings(values: &Value) -> Option<Vec<dto::GateFindingDto>> {
    let mut rows = values.as_array()?.clone();
    for row in &mut rows {
        finding(row);
    }
    serde_json::from_value(Value::Array(rows)).ok()
}

#[cfg(feature = "rest")]
pub(crate) struct Ledger<T>(pub T);

#[cfg(feature = "rest")]
trait LedgerView {
    type Open: serde::de::DeserializeOwned + serde::Serialize;
}

#[cfg(feature = "rest")]
macro_rules! view {
    ($($response:ident),+) => {
        $(impl LedgerView for dto::$response {
            type Open = crate::models_generated::$response;
        })+
    };
}

#[cfg(feature = "rest")]
view!(
    ProposeClaimResponse,
    AppendEventsResponse,
    GetClaimResponse,
    FactsResponse,
    FindingsResponse,
    PromisesResponse
);

#[cfg(feature = "rest")]
impl<'de, T: serde::de::DeserializeOwned + LedgerView> Deserialize<'de> for Ledger<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        fn claim(row: &mut Value) {
            // Match the existing gRPC decoder. Only an explicit accepted
            // status may indicate that a claim passed the gates.
            fallback::<dto::ClaimTypeDto>(row, "claim_type", "fact");
            fallback::<dto::ClaimStatusDto>(row, "status", "disputed");
            fallback::<dto::ProvenanceDto>(row, "provenance", "emergent");
        }

        // Decode the released type first. Use the matching generated view
        // for open labels. Both enforce integer bounds and reject duplicate
        // fields before a JSON map could silently collapse them.
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Wire<Released, Open> {
            Current(Released),
            Newer(Open),
        }
        let mut body = match Wire::<T, T::Open>::deserialize(deserializer)? {
            Wire::Current(response) => return Ok(Self(response)),
            Wire::Newer(open) => serde_json::to_value(open).map_err(serde::de::Error::custom)?,
        };
        if let Some(row) = body.get_mut("claim") {
            claim(row);
        }
        for key in ["claims", "facts"] {
            if let Some(rows) = body.get_mut(key).and_then(Value::as_array_mut) {
                rows.iter_mut().for_each(claim);
            }
        }
        for key in ["findings", "overdue_findings"] {
            if let Some(rows) = body.get_mut(key).and_then(Value::as_array_mut) {
                for row in rows {
                    finding(row);
                    if let Some(stored) = row.get_mut("finding") {
                        finding(stored);
                    }
                }
            }
        }
        T::deserialize(body)
            .map(Self)
            .map_err(serde::de::Error::custom)
    }
}
