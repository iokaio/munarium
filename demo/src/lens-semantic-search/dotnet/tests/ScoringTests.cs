// SPDX-License-Identifier: Apache-2.0
using Xunit;

public sealed class ScoringTests
{
    [Fact]
    public void RankRequiresExpectedSourceAndExcerpt()
    {
        Hit[] hits = [
            new("first", "wanted", "demo/wanted.txt", "hash", "unrelated"),
            new("second", "other", "demo/other.txt", "hash", "expected excerpt"),
            new("third", "wanted", "demo/wanted.txt", "hash", "the expected excerpt"),
        ];
        Assert.Equal(3, Scoring.Rank(hits, "wanted.txt", "expected excerpt"));
        Assert.Equal(0, Scoring.Rank(hits, "wanted.txt", "missing"));
    }

    [Fact]
    public void ComparesRanksAndRejectsRollbackDrift()
    {
        var report = new[] { "hash", "semantic", "rerank", "rollback" }
            .ToDictionary(phase => phase, _ => new Dictionary<string, Hit[]> { ["01"] = [] });
        Hit[] found = [new("first", "wanted", "demo/wanted.txt", "hash", "expected excerpt")];
        report["semantic"]["01"] = found;
        string[][] key = [["01", "wanted.txt", "expected excerpt"]];
        Assert.Contains("01 | wanted.txt | - | 1 | - | -", Scoring.Table(report, key));
        Assert.Contains("Top-5 hits | /1 | 0 | 1 | 0 | 0", Scoring.Table(report, key));
        report["rollback"]["01"] = found;
        Assert.Throws<InvalidDataException>(() => Scoring.Table(report, key));
    }
}
