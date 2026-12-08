// SPDX-License-Identifier: Apache-2.0
// Offline pins for a session turn's skipped collections (Server 1.6.0). REST
// returns `skipped` as an array of {collection, reason}, or omits it for a
// turn recorded before Server 1.6.0. The typed gRPC SessionTurn carries the
// same array as `skipped_json`: "[]" = none skipped, "" = not recorded.

using System.Text.Json;
using Xunit;

namespace Ioka.Munarium.Client.Tests;

public class SessionSkippedTests
{
    private static Mmp.V1.GetSessionResponse Session(params string[] skippedJson)
    {
        var resp = new Mmp.V1.GetSessionResponse { SessionId = "s-1" };
        for (var i = 0; i < skippedJson.Length; i++)
        {
            resp.Turns.Add(new Mmp.V1.SessionTurn
            {
                Ordinal = (uint)i + 1,
                Query = "q",
                SkippedJson = skippedJson[i],
            });
        }
        return resp;
    }

    [Fact]
    public void GrpcSkippedJsonMapsToTheRestShape()
    {
        var turns = GrpcTransport.ToSession(Session(
            """[{"collection":"pending","reason":"no_active_index"}]""",
            "[]",
            "",
            "not json",
            """[{"collection":"pending"}]""")).Turns;

        var listed = Assert.Single(turns[0].Skipped!);
        Assert.Equal(new SkippedCollection { Collection = "pending", Reason = "no_active_index" }, listed);
        Assert.Empty(turns[1].Skipped!);
        Assert.Null(turns[2].Skipped);
        Assert.Null(turns[3].Skipped);
        Assert.Null(turns[4].Skipped);
    }

    [Fact]
    public void RestTurnWithAndWithoutSkippedDecodes()
    {
        const string current = """
            {"ordinal":1,"query":"q","collections_searched":[],"created_at":"t",
             "skipped":[{"collection":"pending","reason":"no_active_index"}]}
            """;
        const string legacy = """
            {"ordinal":1,"query":"q","collections_searched":[],"created_at":"t"}
            """;
        var turn = JsonSerializer.Deserialize(current, MunariumJsonContext.Default.SessionTurn)!;
        Assert.Equal("no_active_index", Assert.Single(turn.Skipped!).Reason);
        Assert.Null(JsonSerializer.Deserialize(legacy, MunariumJsonContext.Default.SessionTurn)!.Skipped);
    }
}
