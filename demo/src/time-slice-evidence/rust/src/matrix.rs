// SPDX-License-Identifier: Apache-2.0
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use munarium_matrix_client::{ClientError, MatrixClient};
use serde_json::Value;
use tokio::time::{sleep, timeout};

fn refusal_code(value: Option<&Value>) -> Option<&str> {
    value?.get("code")?.as_str()
}

fn preserves_publication(published: bool, path: Option<&str>, prior: Option<&str>) -> bool {
    match prior {
        None => !published && path.is_none(),
        Some(prior) => published && path == Some(prior),
    }
}

pub async fn capture_slice(
    matrix: &MatrixClient,
    name: &str,
    date: &str,
    expected_refusal: Option<&str>,
    prior_publication: Option<&str>,
) -> Result<Option<String>> {
    let current = || async {
        Ok::<_, ClientError>(
            matrix
                .query_document_slices(name)
                .await?
                .slices
                .into_iter()
                .find(|status| status.slice == date)
                .map(|status| (status.published, status.path, status.job_id, status.state)),
        )
    };
    let check = |snapshot: &Option<(bool, Option<String>, Option<String>, String)>| {
        let (published, path) = snapshot
            .as_ref()
            .map_or((false, None), |status| (status.0, status.1.as_deref()));
        ensure!(
            preserves_publication(published, path, prior_publication),
            "Unexpected publication while checking refusal of {name}"
        );
        Ok::<_, anyhow::Error>(())
    };
    let before = if expected_refusal.is_some() {
        let before = current().await?;
        check(&before)?;
        before
    } else {
        None
    };
    let accepted = match timeout(
        Duration::from_secs(30),
        matrix.run_query_document(name, date),
    )
    .await
    .context("Matrix did not confirm submission")?
    {
        Ok(accepted) => accepted,
        Err(ClientError::Problem(problem))
            if expected_refusal.is_some()
                && refusal_code(problem.refusal.as_ref()) == expected_refusal =>
        {
            let after = current().await?;
            check(&after)?;
            ensure!(
                before == after,
                "Synchronous refusal changed slice status for {name}"
            );
            return Ok(None);
        }
        Err(error) => return Err(error.into()),
    };
    ensure!(
        accepted.accepted == 1 && accepted.jobs.len() == 1,
        "Expected one accepted job for {name} on {date}"
    );

    timeout(Duration::from_secs(180), async {
        loop {
            for status in matrix.query_document_slices(name).await?.slices {
                if status.slice != date || status.job_id.as_ref() != accepted.jobs.first() {
                    continue;
                }
                if status.state == "failed" {
                    let code = refusal_code(status.refusal.as_ref());
                    let published_as_expected = preserves_publication(
                        status.published,
                        status.path.as_deref(),
                        prior_publication,
                    );
                    if expected_refusal.is_some()
                        && code == expected_refusal
                        && published_as_expected
                    {
                        return Ok(None);
                    }
                    bail!("Capture {name} on {date} failed with {code:?}");
                }
                if status.state == "done" && status.published {
                    let path = status
                        .path
                        .context("Published capture is missing its path")?;
                    ensure!(
                        expected_refusal.is_none(),
                        "Capture unexpectedly published {path}"
                    );
                    return Ok(Some(path));
                }
            }
            sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .with_context(|| format!("Capture {name} on {date} did not finish"))?
}

#[cfg(test)]
mod tests {
    use super::preserves_publication;

    #[test]
    fn refusal_rejects_new_replaced_and_lost_publications() {
        assert!(preserves_publication(false, None, None));
        assert!(preserves_publication(
            true,
            Some("original.md"),
            Some("original.md")
        ));
        assert!(!preserves_publication(true, Some("new.md"), None));
        assert!(!preserves_publication(false, Some("reserved.md"), None));
        assert!(!preserves_publication(false, None, Some("original.md")));
        assert!(!preserves_publication(
            true,
            Some("replacement.md"),
            Some("original.md")
        ));
    }
}
