// SPDX-License-Identifier: Apache-2.0
use std::collections::HashSet;

use munarium_matrix_adapter::{Result, Watermark};
use munarium_matrix_core::checkpoint::Checkpoint;
use munarium_matrix_core::{Column, ColumnType, Refusal, Value};

use crate::projection::attribute_error;
use crate::transport::{Parameter, Query};

const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum OrderValue {
    Integer(i64),
    Text(String),
}

impl OrderValue {
    pub(crate) fn text(self) -> String {
        match self {
            Self::Integer(n) => n.to_string(),
            Self::Text(text) => text,
        }
    }

    fn parameter(&self, name: &'static str) -> Parameter {
        let value = match self {
            Self::Integer(n) => serde_json::Value::from(*n),
            Self::Text(text) => serde_json::Value::from(text.clone()),
        };
        Parameter {
            name: name.into(),
            value,
        }
    }
}

struct Field<'a> {
    column: &'a Column,
    index: usize,
}

impl<'a> Field<'a> {
    fn find(name: &str, columns: &'a [Column]) -> Result<Self> {
        let (index, column) = columns
            .iter()
            .enumerate()
            .find(|(_, column)| column.name == name)
            .ok_or_else(|| attribute_error(name, "must be projected for the watermark"))?;
        if column.nullable || !matches!(column.ty, ColumnType::Int64 | ColumnType::String) {
            return Err(attribute_error(
                name,
                "needs a non-null int64 or string type for watermark ordering",
            ));
        }
        Ok(Self { column, index })
    }

    fn ordered(&self, value: &Value, ordered: bool) -> Result<OrderValue> {
        match value {
            Value::Int64(n) if n.unsigned_abs() <= MAX_SAFE_INTEGER => Ok(OrderValue::Integer(*n)),
            Value::String(text) if ordered || text.is_ascii() => Ok(OrderValue::Text(text.clone())),
            _ => Err(attribute_error(
                &self.column.name,
                "cannot be ordered exactly as a watermark; use binary64-safe integers or ASCII strings where Matrix compares positions locally",
            )),
        }
    }

    fn parse_checkpoint(&self, text: &str, ordered: bool) -> Result<OrderValue> {
        let value = match self.column.ty {
            ColumnType::Int64 => Value::Int64(text.parse::<i64>().map_err(|_| {
                attribute_error(&self.column.name, "has an invalid int64 in the checkpoint")
            })?),
            _ => Value::String(text.into()),
        };
        self.ordered(&value, ordered)
    }

    fn expression(&self) -> String {
        crate::field_expr(&self.column.name)
    }

    fn invalid_predicate(&self, expression: &str) -> String {
        let function = match self.column.ty {
            ColumnType::Int64 => "IS_NUMBER",
            _ => "IS_STRING",
        };
        format!("NOT {function}({expression})")
    }
}

pub(crate) type Pair = (OrderValue, Option<OrderValue>);

pub(crate) struct Position<'a> {
    watermark: Field<'a>,
    tie_break: Option<Field<'a>>,
    anchor: Option<Pair>,
    ordered: bool,
    inclusive: bool,
    seen: HashSet<Pair>,
}

impl<'a> Position<'a> {
    pub(crate) fn new(
        watermark: Watermark<'_>,
        columns: &'a [Column],
        checkpoint: &Checkpoint,
        single_partition: bool,
    ) -> Result<Self> {
        let column = Field::find(watermark.column, columns)?;
        let tie_break = watermark
            .tie_break
            .map(|name| Field::find(name, columns))
            .transpose()?;
        // A single-property ORDER BY can omit undefined values. Keep that
        // query unordered so projection validation sees every candidate.
        let ordered = single_partition && tie_break.is_some();
        let anchor = match (&checkpoint.watermark, &checkpoint.tie_break, &tie_break) {
            (None, None, _) => None,
            (Some(value), None, None) => Some((column.parse_checkpoint(value, ordered)?, None)),
            (Some(value), Some(tie), Some(field)) => Some((
                column.parse_checkpoint(value, ordered)?,
                Some(field.parse_checkpoint(tie, ordered)?),
            )),
            _ => {
                return Err(Refusal::not_covered(
                    "Cosmos DB checkpoint does not match the declared watermark pair",
                ))
            }
        };
        Ok(Self {
            watermark: column,
            tie_break,
            anchor,
            ordered,
            inclusive: watermark.inclusive,
            seen: HashSet::new(),
        })
    }

    pub(crate) fn apply(&self, query: &mut Query) {
        use std::fmt::Write as _;

        let field = self.watermark.expression();
        let tie = self.tie_break.as_ref().map(Field::expression);
        let comparison = if self.inclusive { ">=" } else { ">" };
        if let Some((anchor, anchor_tie)) = &self.anchor {
            let invalid = self.watermark.invalid_predicate(&field);
            if let (Some(anchor_tie), Some(tie), Some(tie_field)) =
                (anchor_tie, &tie, &self.tie_break)
            {
                let invalid_tie = tie_field.invalid_predicate(tie);
                write!(
                    query.query,
                    " WHERE ({field} > @watermark OR ({field} = @watermark AND {tie} {comparison} @tieBreak) OR {invalid} OR {invalid_tie})"
                ).expect("write to String");
                query.parameters.push(anchor_tie.parameter("@tieBreak"));
            } else {
                write!(
                    query.query,
                    " WHERE ({field} {comparison} @watermark OR {invalid})"
                )
                .expect("write to String");
            }
            query.parameters.push(anchor.parameter("@watermark"));
        }
        if self.ordered {
            let tie = self
                .tie_break
                .as_ref()
                .expect("ordered reads have a tie-break");
            write!(
                query.query,
                " ORDER BY {field} ASC, {} ASC",
                tie.expression()
            )
            .expect("write to String");
            query.composite_index = Some(format!(
                "/{} ASC, /{} ASC",
                self.watermark.column.name, tie.column.name
            ));
        }
    }

    pub(crate) fn is_ordered(&self) -> bool {
        self.ordered
    }

    pub(crate) fn repeats_anchor(&self, last_kept: Option<&Pair>) -> bool {
        self.inclusive && self.anchor.as_ref() == last_kept
    }

    pub(crate) fn observe(&mut self, cells: &[Value]) -> Result<Pair> {
        let watermark = self
            .watermark
            .ordered(&cells[self.watermark.index], self.ordered)?;
        let tie_break = self
            .tie_break
            .as_ref()
            .map(|field| field.ordered(&cells[field.index], self.ordered))
            .transpose()?;
        let pair = (watermark, tie_break);
        // A prefix can only be resumed safely if its last position is unique.
        if (self.ordered || !self.inclusive) && !self.seen.insert(pair.clone()) {
            return Err(Refusal::not_covered(
                "Cosmos DB returned a repeated watermark pair; choose a unique tieBreak",
            ));
        }
        Ok(pair)
    }
}
