// SPDX-License-Identifier: Apache-2.0
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using Ioka.Munarium.Client;

if (args is ["score"])
{
    var evidence = JsonSerializer.Deserialize<Dictionary<string, Dictionary<string, Hit[]>>>(
        Console.In.ReadToEnd()) ?? throw new InvalidDataException("Missing evidence");
    Console.WriteLine(Scoring.Table(evidence, Scoring.Rows("/oracle/answers.tsv", 3)));
}
else if (args is ["run"])
{
    await using var rw = Demo.Client("MUNARIUM_TOKEN");
    await using var mgmt = Demo.Client("MUNARIUM_MGMT_TOKEN");
    using var timeout = new CancellationTokenSource(TimeSpan.FromMinutes(12));
    await new Demo(rw, mgmt, timeout.Token).Run();
}
else
{
    throw new ArgumentException("Use run or score");
}

sealed class Demo(ServerApiClient api, ServerApiClient control, CancellationToken ct)
{
    private const string Shape = "support-documents@1";
    private const string EmbedModel = "gte-modernbert-base-int8";
    private const string RerankModel = "gte-reranker-modernbert-base-int8";

    public static ServerApiClient Client(string tokenVariable) => ServerApiClient.Rest(new()
    {
        CaBundleFile = Environment.GetEnvironmentVariable("MUNARIUM_CA_BUNDLE_FILE"),
        Endpoint = Environment.GetEnvironmentVariable("MUNARIUM_REST_URL")
            ?? throw new InvalidOperationException("Set MUNARIUM_REST_URL"),
        Token = Environment.GetEnvironmentVariable(tokenVariable)
            ?? throw new InvalidOperationException($"Set {tokenVariable}"),
        Uid = "lens-demo",
    });

    private static void Require(bool condition, string message)
    {
        if (!condition)
            throw new InvalidOperationException(message);
    }

    private static Dictionary<string, string> PathParameter(string key, string value) => new() { [key] = value };

    private static ApiRequest Yaml(string file) => new()
    {
        Body = File.ReadAllBytes("/fixtures/" + file),
        ContentType = "text/yaml",
    };

    private async Task WaitForServer()
    {
        for (var attempt = 0; attempt < 90; attempt++)
        {
            try
            {
                await api.ReadyzAsync(ct: ct);
            }
            catch (MunariumException)
            {
                await Task.Delay(1000, ct);
                continue;
            }
            Require((await api.VersionInfoAsync(ct: ct)).Json().GetProperty("version").GetString() == "1.6.0",
                "Expected Server 1.6.0");
            return;
        }
        throw new TimeoutException("Server readiness timed out");
    }

    private async Task<JsonElement> Build(string collection, string kind)
    {
        var job = (await api.EnqueueJobAsync(ApiRequest.Json(new { kind, collection_id = collection }), ct)).Json();
        var id = job.GetProperty("job_id").GetString()!;
        for (var attempt = 0; attempt < 180; attempt++)
        {
            var status = (await api.GetJobAsync(new() { Path = PathParameter("job_id", id) }, ct)).Json();
            var state = status.GetProperty("state").GetString();
            if (state == "succeeded")
                return status.GetProperty("result");
            Require(state is "pending" or "running", $"{kind} build failed: {status}");
            await Task.Delay(1000, ct);
        }
        throw new TimeoutException($"Timed out waiting for {kind} job {id}");
    }

    private async Task<int> Bind(string collection, int revision, bool rerank, bool shadow)
    {
        var settings = new Dictionary<string, object>
        {
            ["expected_revision"] = revision,
            ["provider_config"] = "support-lens",
            ["embedding"] = new { model = EmbedModel },
            ["shadow"] = new { semantic_index = shadow, rerank = shadow },
            ["timeout_ms"] = 30000,
        };
        if (rerank)
            settings["rerank"] = new { model = RerankModel, max_candidates = Scoring.TopK };
        var response = await control.PutInferenceAsync(ApiRequest.Json(settings, PathParameter("id", collection)), ct);
        return response.Json().GetProperty("revision").GetInt32();
    }

    private async Task<Hit[]> Search(string collection, string question, string index, string[] stages)
    {
        var response = (await api.HybridSearchAsync(ApiRequest.Json(new
        {
            query = question,
            filter = new { collections = new[] { collection } },
            top_k = Scoring.TopK,
            disclose_execution = true,
        }), ct)).Json();
        var envelope = response.GetProperty("envelope");
        Require(envelope.GetProperty("index_version").GetString() == index, "Unexpected serving index");
        var receipts = response.GetProperty("execution").TryGetProperty("stages", out var seen)
            ? seen.EnumerateArray().ToArray() : [];
        Require(stages.ToHashSet().SetEquals(receipts.Select(receipt => receipt.GetProperty("stage").GetString()!)),
            "Unexpected inference stages");
        foreach (var receipt in receipts)
        {
            Require(receipt.GetProperty("applied").GetBoolean() && receipt.GetProperty("state").GetString() == "ready",
                $"Stage failed: {receipt}");
            if (receipt.GetProperty("stage").GetString() == "reranking")
                Require(receipt.GetProperty("scored").GetInt32() > 0, "Reranker scored no candidates");
        }
        if (stages.Length > 0)
            Require(envelope.GetProperty("provider_fingerprint").GetString()!.EndsWith("/768", StringComparison.Ordinal),
                "Expected 768 dimensions");
        var hits = response.GetProperty("hits").Deserialize<Hit[]>()!;
        Require(hits.Length == Scoring.TopK, "Incomplete retrieval head");
        return hits;
    }

    public async Task Run()
    {
        await WaitForServer();
        var name = "support-" + Guid.NewGuid().ToString("N")[..12];
        Console.Error.WriteLine($"Collection {name}");
        await api.ApplyShapeAsync(Yaml("shape.yaml"), ct);
        var created = await api.CreateCollectionAsync(ApiRequest.Json(new { name, shape_ref = Shape }), ct);
        var collection = created.Json().GetProperty("id").GetString()!;
        var collectionPath = PathParameter("id", collection);
        var documents = Scoring.Rows("/fixtures/corpus.tsv", 2);
        var questions = Scoring.Rows("/fixtures/questions.tsv", 2);
        Require(documents.Length == 14 && questions.Length == 12, "Unexpected default fixture size");
        var sources = new List<string>();
        foreach (var document in documents)
        {
            var content = Encoding.UTF8.GetBytes(document[1]);
            var sha256 = Convert.ToHexStringLower(SHA256.HashData(content));
            var uploaded = (await api.IngestFileAsync(ApiRequest.Json(new
            {
                filename = "lens-support/" + document[0],
                media_type = "text/plain",
                content_base64 = Convert.ToBase64String(content),
                sha256,
                collections = new[] { name },
            }), ct)).Json();
            Require(!uploaded.TryGetProperty("error", out _) && uploaded.GetProperty("sha256").GetString() == sha256
                && uploaded.GetProperty("bound_to").Deserialize<string[]>()!.SequenceEqual([name]),
                $"Ingest did not verify: {document[0]}");
            sources.Add(uploaded.GetProperty("source_id").GetString()!);
        }
        Console.Error.WriteLine("Building hash index");
        var hash = await Build(collection, "direct");
        Require(hash.GetProperty("committed").GetBoolean(), "Hash build did not commit");
        var hashIndex = hash.GetProperty("index_version_id").GetString()!;
        foreach (var source in sources)
        {
            var stored = (await api.GetSourceAsync(new() { Path = PathParameter("source_id", source) }, ct)).Json();
            Require(stored.GetProperty("extraction_status").GetString() == "ok", "Source extraction failed");
        }
        var verified = (await api.VerifyArtifactsAsync(new() { Path = PathParameter("index_version_id", hashIndex) }, ct))
            .Json().GetProperty("results");
        Require(verified.GetArrayLength() > 0 && verified.EnumerateArray().All(item => item.GetProperty("verified").GetBoolean()),
            "Hash artifact verification failed");
        var activated = (await api.ActivateCollectionIndexAsync(ApiRequest.Json(new
        {
            index_version_id = hashIndex,
            expected_active = hash.GetProperty("expected_active"),
        }, PathParameter("collection_id", collection)), ct)).Json();
        Require(activated.GetProperty("active").GetString() == hashIndex, "Hash index is not active");

        async Task<Dictionary<string, Hit[]>> Evaluate(string index, string[] stages)
        {
            var results = new Dictionary<string, Hit[]>();
            foreach (var question in questions)
                results.Add(question[0], await Search(collection, question[1], index, stages));
            return results;
        }

        var baseline = await Evaluate(hashIndex, []);
        await api.ApplyProviderAsync(Yaml("provider.yaml"), ct);
        var probeRequest = new ApiRequest { Path = PathParameter("name", "support-lens") };
        JsonElement probe = default;
        for (var attempt = 0; attempt < 12; attempt++)
        {
            probe = (await control.ProbeProviderAsync(probeRequest, ct)).Json();
            if (probe.GetProperty("passed").GetBoolean())
                break;
            await Task.Delay(5000, ct);
        }
        Require(probe.GetProperty("passed").GetBoolean() && probe.GetProperty("embed_dimensions").GetInt32() == 768,
            $"Lens probe failed: {probe}");
        Console.Error.WriteLine("Lens probe passed at 768 dimensions; building semantic index");
        await Bind(collection, 0, rerank: true, shadow: true);
        var semantic = await Build(collection, "semantic");
        Require(semantic.GetProperty("complete").GetBoolean()
            && semantic.GetProperty("chunks").GetInt32() == documents.Length
            && semantic.GetProperty("vectors").GetInt32() == documents.Length, "Semantic build did not cover every passage");
        var semanticIndex = semantic.GetProperty("index_version_id").GetString()!;
        Require(semanticIndex != hashIndex, "Expected a separate semantic index");
        for (var i = 0; i < 2; i++)
        {
            var question = questions[i];
            Require((await Search(collection, question[1], hashIndex, [])).SequenceEqual(baseline[question[0]]),
                "Shadow changed serving results");
            var ready = false;
            for (var attempt = 0; attempt < 60; attempt++)
            {
                var state = (await control.GetInferenceAsync(new() { Path = collectionPath }, ct)).Json();
                var attempts = state.GetProperty("usage").EnumerateArray()
                    .Where(usage => usage.GetProperty("purpose").GetString() == "shadow")
                    .Sum(usage => usage.GetProperty("attempts").GetInt32());
                if (attempts >= (i + 1) * 2)
                {
                    ready = true;
                    break;
                }
                await Task.Delay(1000, ct);
            }
            Require(ready, $"Shadow attempts missing for {question[0]}");
        }

        async Task<int> Transition(bool enroll, int expected)
        {
            var request = ApiRequest.Json(new { expected_revision = expected }, collectionPath);
            var state = (await (enroll
                ? control.EnrollInferenceAsync(request, ct)
                : control.RollbackInferenceAsync(request, CancellationToken.None))).Json();
            Require(state.GetProperty("state").GetString() == (enroll ? "enrolled" : "rolled_back")
                && state.GetProperty("active_index_id").GetString() == (enroll ? semanticIndex : hashIndex)
                && state.GetProperty("prior_index_id").GetString() == hashIndex,
                "Inference transition selected the wrong index");
            return state.GetProperty("revision").GetInt32();
        }

        var built = (await control.GetInferenceAsync(new() { Path = collectionPath }, ct)).Json();
        Require(built.GetProperty("active_index_id").GetString() == hashIndex
            && built.GetProperty("semantic_index_id").GetString() == semanticIndex
            && built.GetProperty("semantic_chunks").GetInt32() == documents.Length
            && built.GetProperty("semantic_vectors").GetInt32() == documents.Length,
            "Semantic index changed before enrollment");
        var revision = await Bind(collection, built.GetProperty("revision").GetInt32(), rerank: false, shadow: false);
        Console.Error.WriteLine("Evaluating enrolled semantic index");
        revision = await Transition(true, revision);
        Dictionary<string, Hit[]> semanticHits;
        try
        {
            semanticHits = await Evaluate(semanticIndex, ["embedding"]);
        }
        finally
        {
            revision = await Transition(false, revision);
        }
        revision = await Bind(collection, revision, rerank: true, shadow: false);
        Console.Error.WriteLine("Evaluating the same index with Lens reranking");
        revision = await Transition(true, revision);
        Dictionary<string, Hit[]> reranked;
        try
        {
            reranked = await Evaluate(semanticIndex, ["embedding", "reranking"]);
        }
        finally
        {
            await Transition(false, revision);
        }
        var restored = await Evaluate(hashIndex, []);
        Require(Scoring.SameResults(baseline, restored), "Rollback did not restore every ordered hash result");
        Console.Error.WriteLine("Hash index and ordered results restored");
        Console.WriteLine(JsonSerializer.Serialize(new Dictionary<string, Dictionary<string, Hit[]>>
        {
            ["hash"] = baseline,
            ["semantic"] = semanticHits,
            ["rerank"] = reranked,
            ["rollback"] = restored,
        }));
    }
}
