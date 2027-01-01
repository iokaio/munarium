// SPDX-License-Identifier: Apache-2.0
using System.Runtime.CompilerServices;
using System.Text.Json;
using System.Security.Cryptography;
using Google.Protobuf;
using Grpc.Core;
using Grpc.Net.Client;

namespace Ioka.Munarium.Client;

/// <summary>Lossless request for a named Server API operation. Path/query values are unescaped.</summary>
public sealed record ApiRequest
{
    public IReadOnlyDictionary<string, string> Path { get; init; } = new Dictionary<string, string>();
    public IReadOnlyList<KeyValuePair<string, string>> Query { get; init; } = [];
    public byte[] Body { get; init; } = [];
    public string ContentType { get; init; } = "";
    public IReadOnlyDictionary<string, string> SourceHeaders { get; init; } = new Dictionary<string, string>();
    public string? IdempotencyKey { get; init; }
    /// <summary>Replace only the page, preserving filters and order on either transport.</summary>
    public ApiRequest WithReportPage(int limit, string? cursor = null)
    {
        var query = Query.Where(pair => pair.Key is not ("limit" or "cursor")).ToList();
        query.Add(new("limit", limit.ToString(System.Globalization.CultureInfo.InvariantCulture)));
        if (cursor != null) query.Add(new("cursor", cursor));
        return this with { Query = query };
    }
    public static ApiRequest Json<T>(T value, IReadOnlyDictionary<string, string>? path = null) =>
        new() { Body = JsonSerializer.SerializeToUtf8Bytes(value), ContentType = "application/json", Path = path ?? new Dictionary<string, string>() };
}

/// <summary>JSON, YAML or binary response; streaming methods return incremental body fragments.</summary>
public sealed record ApiResponse(int Status, string ContentType, byte[] Body)
{
    /// <summary>Null for the last page or an older Server without continuations.</summary>
    public string? NextReportCursor() =>
        Json().TryGetProperty("next_cursor", out var value) ? value.GetString() : null;
    public JsonElement Json() { using var doc = JsonDocument.Parse(Body); return doc.RootElement.Clone(); }
}

/// <summary>Complete named API over REST or gRPC. Calls send once; writes and streams are never replayed.</summary>
public sealed partial class ServerApiClient : IAsyncDisposable
{
    private const int MaxBytes = 256 * 1024 * 1024;
    private readonly MunariumClientOptions _options;
    private readonly HttpClient? _http;
    private readonly GrpcChannel? _channel;
    private readonly bool _ownsTransport;
    private readonly CertificateRefusals? _refusals;
    private ServerApiClient(MunariumClientOptions options, bool grpc)
    {
        options = ClientTls.Normalize(options);
        _options = options;
        _ownsTransport = true;
        _refusals = new CertificateRefusals();
        var handler = ClientTls.CreateHandler(options, grpc, _refusals);
        if (grpc)
        {
            _channel = GrpcChannel.ForAddress(options.Endpoint, new GrpcChannelOptions
            {
                DisposeHttpClient = true,
                HttpHandler = handler,
                MaxReceiveMessageSize = MaxBytes + 65536,
                MaxSendMessageSize = MaxBytes + 65536,
            });
        }
        else
        {
            _http = new HttpClient(handler) { Timeout = Timeout.InfiniteTimeSpan };
        }
    }
    public static ServerApiClient Rest(MunariumClientOptions options) => new(options, false);
    public static ServerApiClient Grpc(MunariumClientOptions options) => new(options, true);
    private ServerApiClient(MunariumClientOptions options, HttpClient? http, GrpcChannel? channel)
    {
        _options = ClientTls.Normalize(options);
        _http = http;
        _channel = channel;
        _ownsTransport = false;
    }
    /// <summary>Use a caller-owned HTTP client configured for mTLS. Retain certificate validation and disable redirects.</summary>
    public static ServerApiClient Rest(MunariumClientOptions options, HttpClient client) => new(options, client ?? throw new ArgumentNullException(nameof(client)), null);
    /// <summary>Use a caller-owned authenticated gRPC channel. Disposing this API client leaves the channel open.</summary>
    public static ServerApiClient Grpc(MunariumClientOptions options, GrpcChannel channel) => new(options, null, channel ?? throw new ArgumentNullException(nameof(channel)));
    public ValueTask DisposeAsync() { if (_ownsTransport) { _http?.Dispose(); _channel?.Dispose(); } return ValueTask.CompletedTask; }

    internal static string UriFor(string template, ApiRequest request)
    {
        foreach (var (key, value) in request.Path)
        {
            var marker = "{" + key + "}";
            if (!template.Contains(marker, StringComparison.Ordinal) || value is "" or "." or "..") throw new InvalidInputException("invalid path parameter");
            template = template.Replace(marker, Uri.EscapeDataString(value), StringComparison.Ordinal);
        }
        if (template.Contains('{')) throw new InvalidInputException("missing path parameter");
        return template + (request.Query.Count == 0 ? "" : "?" + string.Join("&", request.Query.Select(p => Uri.EscapeDataString(p.Key) + "=" + Uri.EscapeDataString(p.Value))));
    }
    private static Method<Mmp.V1.ServerApiRequest, Mmp.V1.ServerApiResponse> Rpc(string name, MethodType type) =>
        new(type, "mmp.v1.ServerApiService", name,
            Marshallers.Create((Mmp.V1.ServerApiRequest value) => value.ToByteArray(), bytes => Mmp.V1.ServerApiRequest.Parser.ParseFrom(bytes)),
            Marshallers.Create((Mmp.V1.ServerApiResponse value) => value.ToByteArray(), bytes => Mmp.V1.ServerApiResponse.Parser.ParseFrom(bytes)));
    private CallOptions Options(ApiRequest request, string method, CancellationToken ct)
    {
        var headers = new Metadata();
        if (_options.Token != null) headers.Add("authorization", "Bearer " + _options.Token);
        if (_options.Uid != null) headers.Add("munarium-uid", _options.Uid);
        if (request.IdempotencyKey != null || method != "GET") headers.Add("idempotency-key", request.IdempotencyKey ?? Guid.NewGuid().ToString());
        return new(headers, method == "GET" ? DateTime.UtcNow + _options.RequestTimeout : null, ct);
    }
    internal static Mmp.V1.ServerApiRequest Proto(ApiRequest request)
    {
        if (request.Body.Length > MaxBytes) throw new InvalidInputException("request exceeds payload budget");
        var result = new Mmp.V1.ServerApiRequest { Body = ByteString.CopyFrom(request.Body), ContentType = request.ContentType };
        foreach (var (key, value) in request.Path) result.PathParameters.Add(key, value);
        foreach (var (key, value) in request.Query) result.QueryParameters.Add(new Mmp.V1.ServerApiParameter { Name = key, Value = value });
        foreach (var (key, value) in request.SourceHeaders) result.SourceHeaders.Add(key, value);
        return result;
    }
    private HttpRequestMessage HttpRequest(string method, string path, string media, ApiRequest input)
    {
        var request = new HttpRequestMessage(new HttpMethod(method), _options.Endpoint.TrimEnd('/') + UriFor(path, input)) { Content = new ByteArrayContent(input.Body) };
        request.Content.Headers.ContentType = System.Net.Http.Headers.MediaTypeHeaderValue.Parse(input.ContentType.Length == 0 ? media : input.ContentType);
        foreach (var (key, value) in input.SourceHeaders)
        {
            if (key is not ("x-filename" or "x-content-sha256" or "x-shape-ref" or "x-document-date")) throw new InvalidInputException("unsupported source header");
            request.Headers.Add(key, value);
        }
        if (_options.Token != null) request.Headers.Authorization = new("Bearer", _options.Token);
        if (_options.Uid != null) request.Headers.Add("X-Munarium-Uid", _options.Uid);
        if (input.IdempotencyKey != null || method != "GET") request.Headers.Add("Idempotency-Key", input.IdempotencyKey ?? Guid.NewGuid().ToString());
        return request;
    }
    private static async Task<byte[]> ReadBounded(HttpContent content, CancellationToken ct)
    {
        await using var source = await content.ReadAsStreamAsync(ct).ConfigureAwait(false);
        using var result = new MemoryStream(); var buffer = new byte[65536];
        while (true) { var count = await source.ReadAsync(buffer, ct).ConfigureAwait(false); if (count == 0) break;
            if (result.Length + count > MaxBytes) throw new MunariumTransportException("response exceeds payload budget");
            result.Write(buffer, 0, count); }
        return result.ToArray();
    }
    private async Task<ApiResponse> CallAsync(string rpc, string method, string path, string media, ApiRequest input, CancellationToken ct)
    {
        if (input.Body.Length > MaxBytes) throw new InvalidInputException("request exceeds payload budget");
        bool records = path is "/v1/answer-feedback" or "/v1/vocabulary-proposals"
            or "/v1/reviews" or "/v1/reviews/{id}"
            or "/v1/certified-answers" or "/v1/certified-answers/{id}"
            or "/v1/certified-answers/{id}/withdraw" or "/v1.2/collections/{id}/certified-answers";
        var refusal = _refusals?.Begin();
        if (_channel != null)
        {
            try { using var call = _channel.CreateCallInvoker().AsyncUnaryCall(Rpc(rpc, MethodType.Unary), null, Options(input, method, ct), Proto(input));
                var response = await call.ResponseAsync.ConfigureAwait(false); return new((int)response.Status, response.ContentType, response.Body.ToByteArray()); }
            catch (RpcException error) when (records && error.StatusCode == StatusCode.Unimplemented)
            {
                throw new UnexpectedServerException($"Server does not provide this route: {path}");
            }
            catch (RpcException error) { throw Errors.FromRpc(error, refusal); }
        }
        using var deadline = CancellationTokenSource.CreateLinkedTokenSource(ct);
        if (method == "GET") deadline.CancelAfter(_options.RequestTimeout);
        try { using var request = HttpRequest(method, path, media, input);
            using var response = await _http!.SendAsync(request, HttpCompletionOption.ResponseHeadersRead, deadline.Token).ConfigureAwait(false);
            var body = await ReadBounded(response.Content, deadline.Token).ConfigureAwait(false);
            if (records && (int)response.StatusCode == 404 && body.Length == 0)
                throw new UnexpectedServerException($"Server does not provide this route: {path}", 404);
            if (!response.IsSuccessStatusCode) throw Errors.FromProblem((int)response.StatusCode, System.Text.Encoding.UTF8.GetString(body), RestTransport.RetryAfter(response));
            return new((int)response.StatusCode, response.Content.Headers.ContentType?.ToString() ?? "", body); }
        catch (Exception error) when (error is HttpRequestException or IOException) { throw new MunariumTransportException(CertificateFailure.WireDetail(error, refusal)); }
    }
    private static async Task<bool> Next(IAsyncStreamReader<Mmp.V1.ServerApiResponse> stream, CertificateRefusal? refusal, CancellationToken ct, bool original)
    {
        try { return await stream.MoveNext(ct).ConfigureAwait(false); }
        catch (RpcException error) when (original && error.StatusCode == StatusCode.Unimplemented)
        { throw new MunariumTransportException("original download unavailable on this older Server"); }
        catch (RpcException error) { throw Errors.FromRpc(error, refusal); }
    }
    private static async Task<T> Wire<T>(Task<T> io, CertificateRefusal? refusal)
    {
        try { return await io.ConfigureAwait(false); }
        catch (Exception error) when (error is HttpRequestException or IOException) { throw new MunariumTransportException(CertificateFailure.WireDetail(error, refusal)); }
    }
    private sealed class OriginalCheck(ApiRequest request) : IDisposable
    {
        private readonly IncrementalHash _hash = IncrementalHash.CreateHash(HashAlgorithmName.SHA256);
        private readonly bool _partial = request.Query.Any(p => p.Key == "range");
        private long _length;

        public void Add(ApiResponse part)
        {
            if (part.Status != (_partial ? 206 : 200))
                throw new MunariumTransportException("unexpected original response");
            _hash.AppendData(part.Body);
            _length += part.Body.Length;
        }

        public void Finish(string? digest, long? length)
        {
            var actual = Convert.ToHexString(_hash.GetHashAndReset()).ToLowerInvariant();
            if (length != _length || actual != digest || (_partial ? _length == 0 :
                !request.Path.TryGetValue("sha256", out var pin) || actual != pin))
                throw new MunariumTransportException("incomplete original or SHA-256 mismatch");
        }

        public void Dispose() => _hash.Dispose();
    }

    private async IAsyncEnumerable<ApiResponse> StreamAsync(string rpc, string method, string path, string media, ApiRequest input, [EnumeratorCancellation] CancellationToken ct)
    {
        if (input.Body.Length > MaxBytes) throw new InvalidInputException("request exceeds payload budget");
        using var check = rpc == "DownloadOriginal" ? new OriginalCheck(input) : null;
        var refusal = _refusals?.Begin();
        if (_channel != null)
        {
            using var call = _channel.CreateCallInvoker().AsyncServerStreamingCall(Rpc(rpc, MethodType.ServerStreaming), null, Options(input, method, ct), Proto(input));
            while (await Next(call.ResponseStream, refusal, ct, check != null).ConfigureAwait(false))
            {
                var message = call.ResponseStream.Current;
                var part = new ApiResponse((int)message.Status, message.ContentType, message.Body.ToByteArray());
                check?.Add(part);
                yield return part;
            }
            if (check != null)
            {
                var metadata = await call.ResponseHeadersAsync.ConfigureAwait(false);
                check.Finish(metadata.GetValue("x-content-sha256"),
                    long.TryParse(metadata.GetValue("x-content-length"), out var length) ? length : null);
            }
            yield break;
        }
        using var request = HttpRequest(method, path, media, input);
        using var response = await Wire(_http!.SendAsync(request, HttpCompletionOption.ResponseHeadersRead, ct), refusal).ConfigureAwait(false);
        if (!response.IsSuccessStatusCode)
        {
            var problem = await Wire(ReadBounded(response.Content, ct), refusal).ConfigureAwait(false);
            if (check != null && (int)response.StatusCode == 404 && problem.Length == 0)
                throw new MunariumTransportException("original download unavailable on this older Server");
            throw Errors.FromProblem((int)response.StatusCode, System.Text.Encoding.UTF8.GetString(problem), RestTransport.RetryAfter(response));
        }
        await using var stream = await Wire(response.Content.ReadAsStreamAsync(ct), refusal).ConfigureAwait(false);
        var buffer = new byte[65536];
        while (true)
        {
            var count = await Wire(stream.ReadAsync(buffer, ct).AsTask(), refusal).ConfigureAwait(false);
            if (count == 0) break;
            var part = new ApiResponse((int)response.StatusCode, response.Content.Headers.ContentType?.ToString() ?? "", buffer[..count]);
            check?.Add(part);
            yield return part;
        }
        check?.Finish(response.Headers.TryGetValues("x-content-sha256", out var values) ? values.FirstOrDefault() : null,
            response.Content.Headers.ContentLength);
    }
}
