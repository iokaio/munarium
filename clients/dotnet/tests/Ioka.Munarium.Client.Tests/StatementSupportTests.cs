// SPDX-License-Identifier: Apache-2.0
using System.Text.Json;
using Xunit;

namespace Ioka.Munarium.Client.Tests;

public class StatementSupportTests
{
    [Fact]
    public void MultiCollectionMatchesRest()
    {
        var turn = new Mmp.V1.TurnResponse { Completion = new Mmp.V1.TurnCompletion() };
        Assert.Null(GrpcTransport.ToTurnResult(turn).Completion!.MultiCollection);
        turn.Completion.MultiCollection = new Mmp.V1.MultiCollection
        {
            Partial = true, Compared = { "north", "south" }, NotSearched = { "west" },
            Conflicts = { new Mmp.V1.CollectionConflict
            {
                Left = new Mmp.V1.ConflictSide { Collection = "north", ChunkId = "doc", IndexVersion = "v", Quote = "12" },
                Right = new Mmp.V1.ConflictSide { Collection = "south", ChunkId = "doc", IndexVersion = "v", Quote = "20" },
            } },
        };
        var grpc = GrpcTransport.ToTurnResult(turn).Completion!.MultiCollection;
        var rest = JsonSerializer.Deserialize<TurnCompletion>("""
            {"provider":"fixture","model":"fixed","text":"Example.","multi_collection":{
            "compared":["north","south"],"not_searched":["west"],"partial":true,
            "exhaustive":false,"unverified":0,"statements":[],"conflicts":[{
            "left":{"collection":"north","chunk_id":"doc","index_version":"v","quote":"12"},
            "right":{"collection":"south","chunk_id":"doc","index_version":"v","quote":"20"}}]}}
            """)!.MultiCollection;
        Assert.NotNull(grpc);
        Assert.NotNull(rest);
        Assert.Equal(rest.NotSearched, grpc.NotSearched);
        Assert.Equal(Assert.Single(rest.Conflicts), Assert.Single(grpc.Conflicts));
    }

    [Fact]
    public void CertifiedCompletionMatchesRest()
    {
        var turn = new Mmp.V1.TurnResponse { Completion = new Mmp.V1.TurnCompletion() };
        Assert.Null(GrpcTransport.ToTurnResult(turn).Completion!.Certification);
        turn.Completion.Certification = new Mmp.V1.Certification { Id = 42, ReviewedAt = "2027-01-05T14:02:00Z" };
        var rest = JsonSerializer.Deserialize<TurnCompletion>("""
            {"provider":"fixture","model":"fixed","text":"Example.",
             "certification":{"id":42,"reviewed_at":"2027-01-05T14:02:00Z"}}
            """)!.Certification;
        Assert.NotNull(rest);
        Assert.Equal(42, rest.Id);
        Assert.Equal(rest, GrpcTransport.ToTurnResult(turn).Completion!.Certification);
    }

    [Fact]
    public void ModelContextMatchesRest()
    {
        var turn = new Mmp.V1.TurnResponse { Completion = new Mmp.V1.TurnCompletion() };
        Assert.Null(GrpcTransport.ToTurnResult(turn).Completion!.ModelContext);
        turn.ShortenedStages.Add("lexical");
        Assert.Equal("lexical", Assert.Single(GrpcTransport.ToTurnResult(turn).ShortenedStages));
        turn.Completion.ModelContext = new Mmp.V1.ModelContext
        {
            Window = "known", WindowTokens = 8192, Estimate = "utf8_bytes_plus_32",
            PassagesSent = 2, PassagesOmitted = 1, ReservedOutputTokens = 1024,
        };
        var rest = JsonSerializer.Deserialize<TurnCompletion>("""
            {"provider":"fixture","model":"fixed","text":"Example.","model_context":{
            "window":"known","window_tokens":8192,"estimate":"utf8_bytes_plus_32",
            "passages_sent":2,"passages_omitted":1,"reserved_output_tokens":1024}}
            """)!.ModelContext;
        Assert.NotNull(rest);
        Assert.Equal(rest, GrpcTransport.ToTurnResult(turn).Completion!.ModelContext);
    }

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
