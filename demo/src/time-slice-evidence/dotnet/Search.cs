// SPDX-License-Identifier: Apache-2.0
using System.Net.Http.Json;
using System.Text.Json;
using Ioka.Munarium.Client;

internal sealed partial class Workflow
{
    private const string Provider = "workshop-lens";

    private async Task BuildHashIndexAsync()
    {
        await OkAsync(server.ApplyShapeAsync(Yaml("shape")), "Apply workshop shape");
        await OkAsync(server.ApplyRunbookAsync(Yaml("runbook")), "Apply workshop runbook");
        var started = await OkAsync(server.RunRunbookAsync(PathParameter("name", Collection)), "Start workshop runbook");
        var runId = Text(started, "run_id");
        var path = PathParameter("run_id", runId);
        JsonElement run = default;
        await WaitAsync("the workshop index cutover", async () =>
        {
            run = await OkAsync(server.GetRunAsync(path), "Read workshop run");
            var state = Text(run, "state");
            Check(state is "running" or "awaiting_approval", $"Unexpected workshop run state {state}: {run}");
            return state == "awaiting_approval";
        });
        var steps = run.GetProperty("steps").EnumerateArray().ToArray();
        var approval = steps.Single(step => Text(step, "state") == "awaiting_approval");
        Check(Text(approval, "name") == $"cutover:{Collection}", "Unexpected step waiting for approval.");
        var resolved = steps.Single(step => Text(step, "name") == $"resolveSources:{Collection}");
        var details = resolved.GetProperty("detail");
        Check(details.GetProperty("sources").GetInt32() == 6
            && details.GetProperty("missing_declared_hashes").GetArrayLength() == 0,
            "The index did not resolve all six sources.");
        var ordinal = approval.GetProperty("ordinal").GetInt32();
        await OkAsync(server.ApproveStepAsync(new ApiRequest
        {
            Path = new Dictionary<string, string> { ["run_id"] = runId, ["ordinal"] = ordinal.ToString() },
        }), "Approve the scoped index cutover");
        await WaitAsync("the approved workshop index", async () =>
        {
            var state = Text(await OkAsync(server.GetRunAsync(path), "Read approved workshop run"), "state");
            Check(state is "running" or "done", $"Unexpected state after index cutover: {state}.");
            return state == "done";
        });
    }

    private async Task EnrollLensAsync()
    {
        await OkAsync(server.ApplyProviderAsync(Yaml("lens")), "Apply Lens provider");
        var probe = await OkAsync(serverManagement.ProbeProviderAsync(PathParameter("name", Provider)), "Probe Lens provider");
        Check(probe.GetProperty("passed").GetBoolean(), "The Lens provider probe failed.");
        var bindingPath = new Dictionary<string, string> { ["id"] = Collection };
        var binding = await OkAsync(serverManagement.PutInferenceAsync(ApiRequest.Json(new
        {
            expected_revision = 0,
            provider_config = Provider,
            embedding = new { model = "gte-modernbert-base-int8" },
            rerank = new { model = "gte-reranker-modernbert-base-int8", max_candidates = 8 },
            shadow = new { semantic_index = false, rerank = false },
            timeout_ms = 60000,
        }, bindingPath)), "Bind Lens to the workshop collection");
        var job = await RestAsync(HttpMethod.Post, "/v1/index-build-jobs", new
        {
            kind = "semantic",
            collection_id = Text(binding, "collection_id"),
        });
        var jobId = Uri.EscapeDataString(Text(job, "job_id"));
        await WaitAsync("the semantic index build", async () =>
        {
            var status = await RestAsync(HttpMethod.Get, $"/v1/index-build-jobs/{jobId}");
            var state = Text(status, "state");
            Check(state is not ("failed" or "cancelled" or "superseded"), $"Semantic index build ended with {state}.");
            return state == "succeeded";
        });
        var current = await OkAsync(serverManagement.GetInferenceAsync(new ApiRequest { Path = bindingPath }),
            "Read current inference binding");
        await OkAsync(serverManagement.EnrollInferenceAsync(ApiRequest.Json(new
        {
            expected_revision = current.GetProperty("revision").GetInt64(),
        }, bindingPath)), "Enroll the new semantic index");
    }

    private async Task<JsonElement> SearchAsync(string query, bool semantic)
    {
        var result = await OkAsync(server.HybridSearchAsync(ApiRequest.Json(new
        {
            query,
            top_k = 20,
            filter = new { collections = new[] { Collection } },
            disclose_execution = true,
        })), "Search the workshop collection");
        var execution = result.GetProperty("execution");
        var applied = execution.TryGetProperty("stages", out var stages)
            ? stages.EnumerateArray().Where(stage => stage.GetProperty("applied").GetBoolean())
                .Select(stage => Text(stage, "stage")).ToHashSet(StringComparer.Ordinal)
            : [];
        Check(applied.Contains("embedding") == semantic && applied.Contains("reranking") == semantic,
            "Search execution did not match the requested hash or Lens stage.");
        if (!semantic)
        {
            Check(Text(result.GetProperty("envelope"), "provider_fingerprint") == "local/local-hash@1/256",
                "The hash search did not use Server's local hash embedder.");
        }
        return result.GetProperty("hits");
    }

    private async Task<JsonElement> RestAsync(HttpMethod method, string path, object? body = null)
    {
        // These 1.6.0 operations are absent from the published named SDK API.
        using var request = new HttpRequestMessage(method, path);
        if (body is not null)
        {
            request.Content = JsonContent.Create(body);
        }
        using var response = await http.SendAsync(request);
        Check(response.IsSuccessStatusCode, $"Server {method} {path} returned {(int)response.StatusCode}.");
        using var json = await JsonDocument.ParseAsync(await response.Content.ReadAsStreamAsync());
        return json.RootElement.Clone();
    }

    private ApiRequest Yaml(string name) => new() { Body = File.ReadAllBytes(Asset(name)), ContentType = "text/yaml" };

    private static ApiRequest PathParameter(string key, string value) =>
        new() { Path = new Dictionary<string, string> { [key] = value } };

    private static async Task<JsonElement> OkAsync(Task<ApiResponse> pending, string action)
    {
        var result = await pending;
        Check(result.Status is >= 200 and < 300, $"{action} failed with HTTP {result.Status}.");
        return result.Body.Length == 0 ? default : result.Json();
    }
}
