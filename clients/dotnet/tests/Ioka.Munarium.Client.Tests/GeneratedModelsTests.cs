// SPDX-License-Identifier: Apache-2.0
using System.Text.Json;
using Ioka.Munarium.Client.Generated;
using Xunit;

namespace Ioka.Munarium.Client.Tests;

public class GeneratedModelsTests
{
    [Fact]
    public void OpenLabelsAndFieldsSurviveTheSourceGeneratedContext()
    {
        const string body = """
            {"id":"c","version_id":"v","seq":18446744073709551615,"claim_type":"future",
             "subject":"s","key":"k","value":"v","normalized_text":"s.k=v",
             "status":"future","provenance":"future","future_field":{"n":2}}
            """;
        var schema = OpenApiJsonContext.Default.ClaimDto;
        var claim = JsonSerializer.Deserialize(body, schema)!;
        Assert.Equal(ulong.MaxValue, claim.Seq);
        Assert.Equal("future", claim.ClaimType);
        Assert.Equal("future", claim.Provenance);
        Assert.Equal("future", claim.Status);
        var roundTrip = JsonSerializer.SerializeToElement(claim, schema);
        Assert.Equal("future", roundTrip.GetProperty("status").GetString());
        Assert.Equal(2, roundTrip.GetProperty("future_field").GetProperty("n").GetInt32());

        var finding = JsonSerializer.Deserialize(
            """{"rule_id":"r","severity":"future","message":"m","extra":true}""",
            OpenApiJsonContext.Default.GateFindingDto)!;
        Assert.Equal("future", finding.Severity);
        Assert.True(finding.AdditionalFields!["extra"].GetBoolean());
        var input = new ClaimInput { Subject = "s", Key = "k", Value = "v" };
        Assert.Equal("fact", input.ClaimType);
        Assert.Equal("future", (input with { ClaimType = "future" }).ClaimType);

        var released = JsonSerializer.Deserialize(
            "{\"claim\":" + body + ",\"findings\":[],\"head_seq\":1}",
            MunariumJsonContext.Default.ClaimOutcome)!;
        Assert.Equal("future", released.Claim.Status);
        Assert.True(released.IsDisputed);
        Assert.False(JsonSerializer.SerializeToElement(released, MunariumJsonContext.Default.ClaimOutcome)
            .GetProperty("claim").TryGetProperty("future_field", out _));
        Assert.Null(MunariumJsonContext.Default.GetTypeInfo(typeof(Generated.ClaimDto)));
    }

    [Fact]
    public void AReferenceNamesTheLinesOfItsPassage()
    {
        const string body = """
            {"id":"s1","collection_id":"c","collection_name":"harbor","index_version":"i",
             "source_id":"src","source_path":"a.pdf","source_content_hash":"00","chunk_id":"k",
             "page":2,"page_basis":"document","region":null,"region_missing":"other_text_inside",
             "regions":[{"x":72.0,"y":90.5,"width":400.0,"height":12.0}]}
            """;
        var schema = OpenApiJsonContext.Default.SourceReference;
        var reference = JsonSerializer.Deserialize(body, schema)!;
        Assert.Equal(2UL, reference.Page);
        Assert.Equal("document", reference.PageBasis);
        var line = Assert.Single(reference.Regions!);
        Assert.Equal((72.0, 90.5, 400.0, 12.0), (line.X, line.Y, line.Width, line.Height));
        Assert.Null(reference.Region);
        Assert.Equal("other_text_inside", reference.RegionMissing);

        // A server from before these fields sends none of them.
        const string earlier = """
            {"id":"s1","collection_id":"c","collection_name":"harbor","index_version":"i",
             "source_id":"src","source_path":"a.pdf","source_content_hash":"00","chunk_id":"k"}
            """;
        var older = JsonSerializer.Deserialize(earlier, schema)!;
        Assert.Null(older.Regions);
        Assert.Null(older.RegionMissing);
    }

    [Fact]
    public void ExactUnsignedBoundaries()
    {
        var head = JsonSerializer.Deserialize(
            """{"head_seq":9007199254740993}""", OpenApiJsonContext.Default.HeadResponse)!;
        Assert.Equal(9007199254740993UL, head.HeadSeq);
        var schema = OpenApiJsonContext.Default.AttributedStatementDto;
        const string body = """{"start":0,"end":4294967295,"citations":[],"uncited":true}""";
        var statement = JsonSerializer.Deserialize(body, schema)!;
        Assert.Equal(0U, statement.Start);
        Assert.Equal(uint.MaxValue, statement.End);
        foreach (var value in new[] { "-1", "4294967296", "1.0", "true" })
            Assert.Throws<JsonException>(() => JsonSerializer.Deserialize(
                body.Replace("4294967295", value, StringComparison.Ordinal), schema));
    }

    [Theory]
    [InlineData("-1")]
    [InlineData("1.0")]
    [InlineData("true")]
    [InlineData("18446744073709551616")]
    public void UnsignedPinsRejectNonIntegersAndOverflow(string value)
    {
        Assert.Throws<JsonException>(() => JsonSerializer.Deserialize(
            "{\"head_seq\":" + value + "}", OpenApiJsonContext.Default.HeadResponse));
    }
}
