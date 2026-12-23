// SPDX-License-Identifier: Apache-2.0
using Ioka.Munarium.Matrix.Client;

namespace Ioka.Munarium.Matrix.Client.Examples;

/// <summary>Configure the fictional fixture contracts before running this example.</summary>
public static class QueryDocumentExample
{
    public static QueryDocument Declaration() => new()
    {
        Metadata = new QueryDocumentMetadata { Name = "fictional-pipeline-dotnet", Version = 1 },
        Spec = new QueryDocumentSpec
        {
            OutputPrefix = "reports/fictional-pipeline",
            AuthorizationClass = new QueryDocumentClass { AccessLevel = 0, Compartments = [] },
            Slices = new QueryDocumentDates { Dates = [new DateOnly(2026, 9, 30), new DateOnly(2026, 10, 31)] },
            Sections = [
                new QueryDocumentSection {
                    Name = "joined", Contract = "query-document-joined@1", SourceClass = "readers",
                    Parameters = new Dictionary<string, QueryDocumentParameter> {
                        ["account_id"] = QueryDocumentParameter.LiteralText("int64", "1"),
                        ["as_of"] = QueryDocumentParameter.ForSlice(),
                    },
                },
                new QueryDocumentSection {
                    Name = "events", Contract = "query-document-events@1", SourceClass = "readers",
                    Parameters = new Dictionary<string, QueryDocumentParameter> {
                        ["account_id"] = QueryDocumentParameter.LiteralText("int64", "1"),
                        ["as_of"] = QueryDocumentParameter.ForSlice(),
                    },
                },
            ],
        },
    };

    public static async Task RunAsync(MatrixClient client, CancellationToken ct = default)
    {
        await client.ApplyQueryDocumentAsync(Declaration(), ct);
        var job = await client.RunQueryDocumentAsync("fictional-pipeline-dotnet", new DateOnly(2026, 9, 30), ct);
        Console.WriteLine(string.Join(", ", job.Jobs));
        foreach (var slice in await client.QueryDocumentSlicesAsync("fictional-pipeline-dotnet", ct))
            Console.WriteLine($"{slice.Slice:yyyy-MM-dd} {slice.State} {slice.Path}");
    }
}
