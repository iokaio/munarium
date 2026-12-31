// SPDX-License-Identifier: Apache-2.0
//! Registration and exchange share strict subset semantics.

pub(super) struct Rights<'a> {
    pub(super) scopes: &'a [String],
    pub(super) level: i32,
    pub(super) compartments: &'a [String],
    pub(super) runbooks: &'a [String],
    pub(super) seconds: u64,
}

impl Rights<'_> {
    pub(super) fn permits(&self, requested: &Rights<'_>) -> bool {
        let subset = |wanted: &[String], allowed: &[String]| {
            wanted.iter().all(|item| allowed.contains(item))
        };
        !requested.scopes.is_empty()
            && subset(requested.scopes, self.scopes)
            && (0..=self.level).contains(&requested.level)
            && subset(requested.compartments, self.compartments)
            && subset(requested.runbooks, self.runbooks)
            && (1..=self.seconds).contains(&requested.seconds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_subsets_are_permitted() {
        let ceiling = Rights {
            scopes: &["query".into()],
            level: 2,
            compartments: &["eng".into()],
            runbooks: &["support".into()],
            seconds: 300,
        };
        assert!(ceiling.permits(&ceiling));
        let cases = [
            Rights {
                scopes: &["query".into(), "ingest".into()],
                ..ceiling
            },
            Rights {
                level: 3,
                ..ceiling
            },
            Rights {
                compartments: &["finance".into()],
                ..ceiling
            },
            Rights {
                runbooks: &["ops".into()],
                ..ceiling
            },
            Rights {
                seconds: 301,
                ..ceiling
            },
            Rights {
                scopes: &[],
                ..ceiling
            },
            Rights {
                seconds: 0,
                ..ceiling
            },
            Rights {
                level: -1,
                ..ceiling
            },
        ];
        let permitted = cases
            .iter()
            .map(|request| ceiling.permits(request))
            .collect::<Vec<_>>();
        assert_eq!(permitted, vec![false; cases.len()]);
    }
}
