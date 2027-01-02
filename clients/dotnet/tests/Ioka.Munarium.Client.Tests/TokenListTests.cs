// SPDX-License-Identifier: Apache-2.0
// A list of issued tokens says whether Server left some out, on both transports.

using System.Net;
using System.Text;
using Mmp.V1;
using Xunit;

namespace Ioka.Munarium.Client.Tests;

public class TokenListTests
{
    private sealed class Answer(string body) : HttpMessageHandler
    {
        protected override Task<HttpResponseMessage> SendAsync(
            HttpRequestMessage request, CancellationToken cancellationToken) =>
            Task.FromResult(new HttpResponseMessage(HttpStatusCode.OK)
            {
                Content = new StringContent(body, Encoding.UTF8, "application/json"),
            });
    }

    private const string Token = """
        {"jti":"j","uid":"u","access_level":1,"compartments":[],"scopes":["query"],
         "issued_by":"m","issued_at":"a","expires_at":"b"}
        """;

    [Theory]
    [InlineData(",\"truncated\":true", true)]
    [InlineData(",\"truncated\":false", false)]
    [InlineData("", false)]
    public async Task RestSaysWhetherTheListWasCut(string field, bool cut)
    {
        var body = "{\"tokens\":[" + Token + "]" + field + "}";
        await using var client = MunariumClient.Rest(
            new MunariumClientOptions { Endpoint = "http://127.0.0.1:1" }, new HttpClient(new Answer(body)));
        var list = await client.Tokens.ListResultAsync();
        Assert.Equal(cut, list.Truncated);
        Assert.Equal("j", Assert.Single(list.Tokens).Jti);
        Assert.Equal("j", Assert.Single(await client.Tokens.ListAsync()).Jti);
    }

    [Fact]
    public void GrpcSaysWhetherTheListWasCut()
    {
        var answer = new ListAccessTokensResponse { Truncated = true };
        answer.Tokens.Add(new AccessTokenInfo { Jti = "j" });
        var list = GrpcTransport.IssuedTokens(answer);
        Assert.True(list.Truncated);
        Assert.Equal("j", Assert.Single(list.Tokens).Jti);
    }
}
