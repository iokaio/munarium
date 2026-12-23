// SPDX-License-Identifier: Apache-2.0
using System.Text.Json.Serialization;

public sealed record Hit(
    [property: JsonPropertyName("chunk_id")] string Chunk,
    [property: JsonPropertyName("source_id")] string Source,
    [property: JsonPropertyName("source_path")] string Path,
    [property: JsonPropertyName("source_content_hash")] string Hash,
    [property: JsonPropertyName("text")] string Text);

public static class Scoring
{
    private static readonly string[] Phases = ["hash", "semantic", "rerank", "rollback"];
    public const int TopK = 5;

    public static string[][] Rows(string file, int fields)
    {
        var result = File.ReadLines(file).Where(line => line.Length > 0 && !line.StartsWith('#'))
            .Select(line => line.Split('\t')).ToArray();
        if (result.Any(row => row.Length != fields) || result.Select(row => row[0]).Distinct().Count() != result.Length)
            throw new InvalidDataException($"Invalid fixture rows in {Path.GetFileName(file)}");
        return result;
    }

    public static int Rank(Hit[] hits, string source, string excerpt) =>
        Array.FindIndex(hits, hit => hit.Path.Split('/')[^1] == source
            && hit.Text.Contains(excerpt, StringComparison.Ordinal)) + 1;

    public static bool SameResults(Dictionary<string, Hit[]> first, Dictionary<string, Hit[]> second) =>
        first.Count == second.Count && first.All(pair => second.TryGetValue(pair.Key, out var hits)
            && pair.Value.SequenceEqual(hits));

    public static string Table(Dictionary<string, Dictionary<string, Hit[]>> results, string[][] key)
    {
        var cases = key.Select(row => row[0]).ToHashSet();
        if (!Phases.ToHashSet().SetEquals(results.Keys)
            || Phases.Any(phase => !cases.SetEquals(results[phase].Keys)))
            throw new InvalidDataException("Evidence does not cover all evaluation cases and phases");
        if (!SameResults(results["hash"], results["rollback"]))
            throw new InvalidDataException("Rollback evidence differs from hash evidence");

        var lines = new List<string> { "Case | Expected passage | Hash | Semantic | Rerank | Rollback" };
        var ranks = new List<int[]>();
        foreach (var row in key)
        {
            var values = Phases.Select(phase => Rank(results[phase][row[0]], row[1], row[2])).ToArray();
            ranks.Add(values);
            lines.Add(string.Join(" | ", row.Take(2).Concat(values.Select(value => value == 0 ? "-" : value.ToString()))));
        }
        foreach (var k in new[] { 1, TopK })
        {
            var totals = Enumerable.Range(0, Phases.Length)
                .Select(phase => ranks.Count(values => values[phase] > 0 && values[phase] <= k));
            lines.Add($"Top-{k} hits | /{key.Length} | " + string.Join(" | ", totals));
        }
        return string.Join('\n', lines);
    }
}
