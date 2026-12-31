// SPDX-License-Identifier: Apache-2.0
using System.Text.Json;
using Xunit;

namespace Ioka.Munarium.Client.Tests;

public class StatementSupportTests
{
    [Fact]
    public void OptionalReceiptMatchesRest()
    {
        var turn = new Mmp.V1.TurnResponse { Completion = new Mmp.V1.TurnCompletion() };
        Assert.Null(GrpcTransport.ToTurnResult(turn).Completion!.StatementSupport);
        turn.Completion.StatementSupport = new Mmp.V1.StatementSupport
        {
            Mode = "disclose", NotChecked = 1,
            Results = { new Mmp.V1.StatementResult
            {
                End = 8, Result = "not_checked", Passages = 1, Reason = "timeout",
                ModelRevision = "fixed-v1",
                Limits = new Mmp.V1.StatementLimits { Weak = 0.2, Supported = 0.8 },
            } },
        };
        var grpc = GrpcTransport.ToTurnResult(turn).Completion!.StatementSupport;
        var rest = JsonSerializer.Deserialize<TurnCompletion>("""
            {"provider":"fixture","model":"fixed","text":"Example.","statement_support":{
            "mode":"disclose","refused":false,"supported":0,"weak":0,"unsupported":0,
            "not_checked":1,"not_statement":0,"results":[{"start":0,"end":8,
            "result":"not_checked","passages":1,"reason":"timeout","model_revision":"fixed-v1",
            "limits":{"weak":0.2,"supported":0.8}}]}}
            """)!.StatementSupport;
        Assert.NotNull(grpc);
        Assert.NotNull(rest);
        Assert.Equal(rest.NotChecked, grpc.NotChecked);
        Assert.Equal(Assert.Single(rest.Results), Assert.Single(grpc.Results));
    }
}
