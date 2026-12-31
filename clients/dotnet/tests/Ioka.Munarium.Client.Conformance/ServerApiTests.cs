// SPDX-License-Identifier: Apache-2.0
using System.Globalization;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using Xunit;

namespace Ioka.Munarium.Client.Conformance;

public class ServerApiTests
{
    private static async Task CheckEvidenceTable(
        MunariumClientOptions options, ServerApiClient writer, ServerApiClient admin, bool grpc)
    {
        using var fixture = JsonDocument.Parse(File.ReadAllBytes(
            Path.Combine(AppContext.BaseDirectory, "evidence-table.json")));
        var seed = fixture.RootElement;
        var csv = new StringBuilder(seed.GetProperty("header").GetString());
        var suffix = seed.GetProperty("suffix").GetString();
        for (int i = 0; i < 1001; i++)
            csv.Append('"').Append(i.ToString(CultureInfo.InvariantCulture)).Append('"').Append(suffix);
        var dataBytes = Encoding.UTF8.GetBytes(csv.ToString());
        Assert.Equal(seed.GetProperty("manifest").GetProperty("artifact_hash").GetString(),
            "sha256:" + Convert.ToHexStringLower(SHA256.HashData(dataBytes)));
        var seal = (await writer.SealAsync(ApiRequest.Json(new
        {
            manifest = seed.GetProperty("manifest"),
            bytes_base64 = Convert.ToBase64String(dataBytes),
        }))).Json();
        Assert.Equal("committed", seal.GetProperty("state").GetString());
        var id = seal.GetProperty("evidence_id").GetString()!;
        var request = new ApiRequest { Path = new Dictionary<string, string> { ["evidence_id"] = id } };
        IReadOnlyList<JsonElement> rows;
        if (grpc)
        {
            // The complete API exposes gRPC pages. The typed helpers are REST-only.
            var pages = new List<JsonElement>();
            foreach (var start in new[] { 0, 1000 })
            {
                var page = (await writer.GetRowsAsync(request with
                {
                    Query = [new("from", start.ToString(CultureInfo.InvariantCulture)), new("limit", "1000")],
                })).Json();
                Assert.Equal(id, page.GetProperty("evidence_id").GetString());
                Assert.Equal(start, page.GetProperty("from").GetInt32());
                Assert.Equal(1001, page.GetProperty("total").GetInt32());
                Assert.Equal(start == 0, page.GetProperty("has_more").GetBoolean());
                var data = page.GetProperty("rows");
                Assert.Equal(Math.Min(1000, 1001 - start), data.GetArrayLength());
                pages.AddRange(data.EnumerateArray());
            }
            rows = pages;
        }
        else
        {
            var readUid = $"dotnet-rest-{Guid.NewGuid():N}";
            var countUid = $"dotnet-rest-{Guid.NewGuid():N}";
            await using var reader = MunariumClient.Rest(options with { Uid = readUid });
            await using var counter = MunariumClient.Rest(options with { Uid = countUid });
            rows = await reader.Evidence.AllRowsAsync(id);
            Assert.Equal(1001, await counter.Evidence.CountRowsAsync(id));

            var audit = (await admin.GetAccessesAsync(request)).Json();
            foreach (var uid in new[] { readUid, countUid })
            {
                var starts = audit.GetProperty("accesses").EnumerateArray()
                    .Where(a => a.GetProperty("uid").GetString() == uid &&
                        a.GetProperty("kind").GetString() == "rows" &&
                        a.GetProperty("outcome").GetString() == "ok" &&
                        a.GetProperty("row_limit").GetInt32() == 1000)
                    .Select(a => a.GetProperty("row_from").GetInt32()).Order();
                Assert.Equal(new[] { 0, 1000 }, starts);
            }
        }

        Assert.Equal(1001, rows.Count);
        var expected = seed.GetProperty("expected").Deserialize<Dictionary<string, string?>>()!;
        for (int i = 0; i < rows.Count; i++)
        {
            expected["position"] = i.ToString(CultureInfo.InvariantCulture);
            Assert.True(JsonElement.DeepEquals(JsonSerializer.SerializeToElement(expected), rows[i]),
                $"Unexpected evidence row {i}: {rows[i]}");
        }
    }

    [SkippableTheory]
    [InlineData(false)]
    [InlineData(true)]
    public async Task OperatorConformance(bool grpc)
    {
        var endpoint = Environment.GetEnvironmentVariable(grpc ? "MUNARIUM_GRPC_URL" : "MUNARIUM_REST_URL");
        var mgmt = Environment.GetEnvironmentVariable("MUNARIUM_MGMT_TOKEN");
        var other = Environment.GetEnvironmentVariable("MUNARIUM_OTHER_MGMT_TOKEN");
        var provider = Environment.GetEnvironmentVariable("MUNARIUM_OPERATOR_PROVIDER");
        Skip.If(endpoint == null || mgmt == null || other == null || provider == null,
            "requires the operator conformance fixture and both management tokens");
        var bundle = Environment.GetEnvironmentVariable("MUNARIUM_TEST_CA_BUNDLE_FILE");
        var options = new MunariumClientOptions
        {
            Endpoint = endpoint!,
            Token = mgmt,
            CaBundleFile = bundle,
            Uid = "c01-dotnet",
        };
        ServerApiClient Open(MunariumClientOptions settings) =>
            grpc ? ServerApiClient.Grpc(settings) : ServerApiClient.Rest(settings);

        await using var admin = Open(options);
        var writerOptions = options with { Token = Environment.GetEnvironmentVariable("MUNARIUM_TOKEN") ?? "devtoken" };
        await using var writer = Open(writerOptions);
        await using var foreign = Open(options with { Token = other });
        var statusRequest = new ApiRequest { Path = new Dictionary<string, string> { ["name"] = provider! } };
        var auditRequest = new ApiRequest { Query = [new("operator", "c01-operator"), new("limit", "1")] };
        var window = new ApiRequest { Query = [new("from", "2000-01-01T00:00:00Z"), new("to", "2000-01-02T00:00:00Z")] };

        Assert.Equal(MunariumClient.TargetServerVersion, (await admin.VersionInfoAsync()).Json().GetProperty("version").GetString());
        var status = (await admin.InferenceStatusAsync(statusRequest)).Json();
        Assert.Equal(provider, status.GetProperty("provider_config").GetString());
        Assert.Equal("https", status.GetProperty("scheme").GetString());
        Assert.Equal("127.0.0.1", status.GetProperty("host").GetString());
        Assert.Equal("unreachable", status.GetProperty("readiness").GetProperty("state").GetString());
        var audit = (await admin.ConsoleActionsReportAsync(auditRequest)).Json();
        Assert.Equal("token.revoke", Assert.Single(audit.GetProperty("rows").EnumerateArray()).GetProperty("action").GetString());
        var cursor = audit.GetProperty("next_cursor").GetString();
        Assert.False(string.IsNullOrEmpty(cursor));
        var secondPage = (await admin.ConsoleActionsReportAsync(
            auditRequest with { Query = [.. auditRequest.Query, new("cursor", cursor!)] })).Json();
        Assert.Equal("token.issue", Assert.Single(secondPage.GetProperty("rows").EnumerateArray()).GetProperty("action").GetString());
        Assert.Equal(System.Text.Json.JsonValueKind.Null, secondPage.GetProperty("next_cursor").ValueKind);
        var report = (await admin.InferenceReportAsync(window)).Json();
        Assert.Equal(window.Query[0].Value, report.GetProperty("from").GetString());
        Assert.Equal(window.Query[1].Value, report.GetProperty("to").GetString());
        var row = Assert.Single(report.GetProperty("endpoints").EnumerateArray());
        Assert.Equal(provider, row.GetProperty("provider_config").GetString());
        Assert.Equal(1, row.GetProperty("attempts").GetInt32());
        Assert.Equal(1, row.GetProperty("latency_samples").GetInt32());
        Assert.Equal(17, row.GetProperty("p50_latency_ms").GetDouble());
        Assert.Equal(17, row.GetProperty("p95_latency_ms").GetDouble());
        await Assert.ThrowsAsync<InvalidInputException>(() => admin.ConsoleActionsReportAsync(
            new ApiRequest { Query = [new("limit", "0")] }));
        await Assert.ThrowsAsync<MunariumNotFoundException>(() => foreign.InferenceStatusAsync(statusRequest));
        await Assert.ThrowsAsync<ForbiddenException>(() => writer.InferenceStatusAsync(statusRequest));
        await Assert.ThrowsAsync<ForbiddenException>(() => writer.ConsoleActionsReportAsync(auditRequest));
        await Assert.ThrowsAsync<ForbiddenException>(() => writer.InferenceReportAsync(window));

        await CheckEvidenceTable(writerOptions, writer, admin, grpc);

        if (bundle != null)
        {
            MunariumClient OpenTyped(MunariumClientOptions settings) =>
                grpc ? MunariumClient.Grpc(settings) : MunariumClient.Rest(settings);
            await using var typed = OpenTyped(writerOptions);
            var versionId = await typed.Commands.CreateVersionAsync();
            Assert.Equal(0UL, await typed.Query.HeadAsync(versionId));

            var authority = new Uri(endpoint!).Authority;
            foreach (var variant in new[] { "HTTPS://" + authority, authority })
            {
                var settings = writerOptions with { Endpoint = variant };
                await using var otherTyped = OpenTyped(settings);
                await using var otherApi = Open(settings);
                Assert.Equal(0UL, await otherTyped.Query.HeadAsync(versionId));
                Assert.Equal(MunariumClient.TargetServerVersion, (await otherApi.VersionInfoAsync()).Json().GetProperty("version").GetString());
            }

            var wrong = new UriBuilder(endpoint!)
            {
                Host = Environment.GetEnvironmentVariable("MUNARIUM_TEST_WRONG_TLS_HOST")!,
            };
            foreach (var bad in new[] { writerOptions with { CaBundleFile = null },
                         writerOptions with { Endpoint = wrong.Uri.ToString() } })
            {
                await using var badApi = Open(bad);
                await using var badTyped = OpenTyped(bad with { ReadRetries = 0 });
                await Assert.ThrowsAsync<MunariumTransportException>(() => badApi.VersionInfoAsync());
                await Assert.ThrowsAsync<MunariumTransportException>(() => badTyped.Query.HeadAsync(versionId));
            }
        }
    }

    [SkippableTheory]
    [InlineData(false)]
    [InlineData(true)]
    public async Task VocabularyAndSourceMetadataAcrossTransports(bool grpc)
    {
        var endpoint = Environment.GetEnvironmentVariable(grpc ? "MUNARIUM_GRPC_URL" : "MUNARIUM_REST_URL");
        Skip.If(endpoint == null, "live Server endpoint unset");
        var options = new MunariumClientOptions { Endpoint = endpoint!, Token = Environment.GetEnvironmentVariable("MUNARIUM_TOKEN") ?? "devtoken", Uid = "api-dotnet-conformance" };
        await using var api = grpc ? ServerApiClient.Grpc(options) : ServerApiClient.Rest(options);
        Assert.Equal(MunariumClient.TargetServerVersion, (await api.VersionInfoAsync()).Json().GetProperty("version").GetString());
        var shape = "apiVersion: munarium.ioka.io/v1\nkind: Shape\nmetadata: {name: api-dotnet-docs, version: 1}\nspec:\n  fact:\n    schema: {type: object}\n";
        await api.ApplyShapeAsync(new ApiRequest { Body = Encoding.UTF8.GetBytes(shape), ContentType = "text/yaml" });
        var name = "api-dotnet-" + Guid.NewGuid().ToString("N");
        var collection = (await api.CreateCollectionAsync(ApiRequest.Json(new { name, shape_ref = "api-dotnet-docs@1", access_level = 0, compartments = Array.Empty<string>() }))).Json();
        var path = new Dictionary<string, string> { ["id"] = collection.GetProperty("id").GetString()! };
        var initial = (await api.GetCollectionVocabularyAsync(new ApiRequest { Path = path })).Json();
        var body = ApiRequest.Json(new { revision = initial.GetProperty("revision").GetInt64(), enabled = true, auto_generate = false, sampling = (object?)null, groups = new[] { new[] { "purchase order", "procurement request" } } }, path);
        var saved = (await api.ReplaceCollectionVocabularyAsync(body)).Json();
        Assert.False(saved.GetProperty("auto_generate").GetBoolean());
        Assert.Equal(System.Text.Json.JsonValueKind.Null, saved.GetProperty("sampling").ValueKind);
        await Assert.ThrowsAsync<InvalidInputException>(() => api.ReplaceCollectionVocabularyAsync(body));
        var disabled = (await api.UpdateCollectionVocabularyAsync(ApiRequest.Json(new { revision = saved.GetProperty("revision").GetInt64(), enabled = false }, path))).Json();
        Assert.False(disabled.GetProperty("enabled").GetBoolean());
        Assert.Equal(disabled.GetProperty("revision").GetInt64(), (await api.GetVocabularyRevisionAsync(new ApiRequest { Path = path })).Json().GetProperty("revision").GetInt64());
        var bytes = Encoding.UTF8.GetBytes("A purchase order needs supervisor approval.");
        var filename = name + "/ordering.txt";
        var source = (await api.PutSourceAsync(new ApiRequest { Body = bytes, ContentType = "text/plain", SourceHeaders = new Dictionary<string, string> { ["x-filename"] = filename } })).Json();
        var metadata = (await api.GetSourceAsync(new ApiRequest { Path = new Dictionary<string, string> { ["source_id"] = source.GetProperty("source_id").GetString()! } })).Json();
        Assert.Equal(filename, metadata.GetProperty("filename").GetString());
        await Assert.ThrowsAsync<MunariumNotFoundException>(() => api.GetSourceAsync(new ApiRequest { Path = new Dictionary<string, string> { ["source_id"] = "src-absent" } }));
    }
}
