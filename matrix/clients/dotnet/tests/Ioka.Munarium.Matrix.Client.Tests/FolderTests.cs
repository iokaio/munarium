// SPDX-License-Identifier: Apache-2.0
using System.Net;
using System.Text.Json;
using Xunit;

namespace Ioka.Munarium.Matrix.Client.Tests;

public class FolderTests
{
    [Fact]
    public void FolderAssetMatchesTheServiceScopeAndGrammar()
    {
        Assert.Equal("folder:5a2ec5ed1bffc0b3297c0966c7583a85c403ea14472797273f176e044014ded5",
            FolderSource.ScopeId("docs", "files", "readers"));
        var source = new FolderSource
        {
            Name = "docs", Version = 2, Path = "files", SourceClass = "readers",
            Target = new FolderTarget("fictional", "uploads/readers", "loader", "env:INGEST"),
            MaxBytes = 4096, Include = ["**/*.txt"], Exclude = ["private/**"],
        };
        using var doc = JsonDocument.Parse(source.ToJson());
        var spec = doc.RootElement.GetProperty("spec");
        Assert.Equal("folder", spec.GetProperty("connector").GetString());
        Assert.Equal("files", spec.GetProperty("connection").GetProperty("settings").GetProperty("path").GetString());
        Assert.Equal(4096, spec.GetProperty("maxBytes").GetInt64());
        Assert.Equal("**/*.txt", spec.GetProperty("scope").GetProperty("include")[0].GetString());
        Assert.Throws<ArgumentException>(() => FolderSource.ScopeId("docs", "../escape", "readers"));
    }

    [Fact]
    public async Task DocumentOperationsUseTheManagementRoutes()
    {
        var (client, stub) = Stub.Over(req => req.RequestUri!.AbsolutePath.EndsWith("/sync", StringComparison.Ordinal)
            ? Stub.Json(HttpStatusCode.Accepted, """{"accepted":1,"jobs":["job"],"detail":"queued"}""")
            : Stub.Ok("""{"items":[],"events":[],"ok":true}"""));
        using var _ = client;
        Assert.Equal(1, (await client.SyncDocumentsAsync("docs")).Accepted);
        await client.DocumentStatusAsync("docs", "folder/a & b.txt");
        await client.DocumentSkipsAsync("docs", "a&b", 7);
        await client.DocumentDenialsAsync("a&b", 7);
        await client.AcknowledgeDocumentDenialAsync("denial");
        await client.ResetDocumentPassAsync("docs");
        Assert.Equal("/v1/document-sources/docs/status?itemId=folder%2Fa%20%26%20b.txt", stub.Seen[1].RequestUri!.PathAndQuery);
        Assert.Equal("/v1/document-sources/docs/skips?limit=7&after=a%26b", stub.Seen[2].RequestUri!.PathAndQuery);
        Assert.Equal("/v1/document-denials?limit=7&after=a%26b", stub.Seen[3].RequestUri!.PathAndQuery);
        Assert.Equal("/v1/document-denials/denial/acknowledge", stub.Seen[4].RequestUri!.AbsolutePath);
        Assert.Equal("/v1/document-sources/docs/reset-pass", stub.Seen[5].RequestUri!.AbsolutePath);
    }
}
