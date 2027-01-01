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
