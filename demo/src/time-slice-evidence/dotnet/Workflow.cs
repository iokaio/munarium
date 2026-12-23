// SPDX-License-Identifier: Apache-2.0
using System.Globalization;
using System.Net;
using System.Net.Http.Headers;
using System.Security.Cryptography;
using System.Text.Json;
using Amazon.DynamoDBv2;
using Amazon.DynamoDBv2.Model;
using Ioka.Munarium.Client;
using Ioka.Munarium.Matrix.Client;
using Npgsql;

internal sealed partial class Workflow(
    string fixtures, string folderRoot, Settings settings, MatrixClient matrix,
    MatrixClient matrixManagement, ServerApiClient server, ServerApiClient serverManagement,
    AmazonDynamoDBClient dynamo, NpgsqlDataSource postgres) : IDisposable
{
    private const string Collection = "workshop-evidence";
    private const string Folder = "workshop-policies";
    private const string Production = "production-slices";
    private const string Stock = "stock-slices";
    private const string StockTable = "WorkshopStock";
    private const string HistoryRequired = "query_document_history_required";
    private const string SliceChanged = "query_document_slice_changed";
    private static readonly DateOnly September = new(2026, 9, 30);
    private static readonly DateOnly October = new(2026, 10, 31);
    private readonly HttpClient http = new(new SocketsHttpHandler { AllowAutoRedirect = false })
    {
        BaseAddress = new Uri(settings.ServerUrl),
        Timeout = TimeSpan.FromSeconds(30),
        DefaultRequestHeaders = { Authorization = new AuthenticationHeaderValue("Bearer", settings.ServerRw) },
    };

    public void Dispose() => http.Dispose();

    public async Task<IReadOnlyList<string>> RunAsync()
    {
        http.DefaultRequestHeaders.Add("X-Munarium-Uid", Settings.Uid);
        await WaitAsync("the Matrix REST listener", () => matrix.HealthzAsync());
        Console.Error.WriteLine("Checking the initial and updated policy scans.");
        await ApplyMatrixAsync("folder-source");
        await SyncFolderAsync();
        var originalHandling = await FolderPathAsync("handling.md", "initial");
        var retired = await FolderPathAsync("retired.md", "initial");
        var policies = Path.Combine(folderRoot, "policies");
        foreach (var item in new[] { "handling.md", "dispatch.md" })
        {
            File.Copy(Path.Combine(fixtures, "folder", "updated", item), Path.Combine(policies, item), overwrite: true);
        }
        File.Delete(Path.Combine(policies, "retired.md"));
        await SyncFolderAsync();
        var dispatch = await FolderPathAsync("dispatch.md", "updated");
        var handling = await FolderPathAsync("handling.md", "updated");
        Check(handling == originalHandling, "Editing a policy changed its source path.");
        JsonElement denial = default;
        await WaitAsync("complete folder scan and deletion", async () =>
        {
            var pending = await matrixManagement.DocumentDenialsAsync();
            denial = pending.GetProperty("events").EnumerateArray().SingleOrDefault(item =>
                Text(item, "assetRef") == $"{Folder}@1" && Text(item, "itemId") == "retired.md"
                && Text(item, "serverPath") == retired && Text(item, "reason") == "deleted");
            return denial.ValueKind != JsonValueKind.Undefined;
        });
        await RequireRetiredAsync();
        var retention = await OkAsync(serverManagement.ChangeSourceRetentionAsync(ApiRequest.Json(new { path = retired, action = "deny" })),
            "Deny the retired policy");
        Check(Text(retention, "path") == retired && retention.GetProperty("denied").GetBoolean(),
            "Server did not confirm the exact retired-path denial.");
        var retiredId = Uri.EscapeDataString(Text(retention, "source_id"));
        using var retiredSource = await http.GetAsync($"/v1/sources/{retiredId}");
        Check(retiredSource.StatusCode == HttpStatusCode.Gone, "Server still serves the retired policy.");
        var acknowledgement = await matrixManagement.AcknowledgeDocumentDenialAsync(Text(denial, "id"));
        Check(acknowledgement.GetProperty("acknowledged").GetBoolean(), "Matrix did not acknowledge the retired policy denial.");

        Console.Error.WriteLine("Publishing PostgreSQL and DynamoDB slices.");
        await ApplyMatrixAsync("postgres-source", "workshop-joined", "workshop-orders", Production,
            "dynamo-source", "workshop-stock", Stock);
        await CreateStockTableAsync();
        await StageStockAsync("initial");
        await PublishAsync(Production, September);
        await PublishAsync(Stock, September);
        await ApplySqlAsync("second");
        await StageStockAsync("second");
        await PublishAsync(Production, October);
        await PublishAsync(Stock, October);

        Console.Error.WriteLine("Checking refusal codes and immutable published data.");
        await ApplyMatrixAsync("workshop-no-history", "no-history", "workshop-unbounded", "unbounded-join");
        await RefusalAsync("no-history", HistoryRequired);
        await RefusalAsync("unbounded-join", HistoryRequired);
        Console.Error.WriteLine("Building the hash index and resolving sealed evidence.");
        await BuildHashIndexAsync();
        var hash = await VerifySearchAsync(handling, dispatch);
        await ApplySqlAsync("changed");
        await RefusalAsync(Production, SliceChanged);
        Console.Error.WriteLine("Enrolling Lens CPU and checking semantic citations.");
        await EnrollLensAsync();
        var lens = await VerifySearchAsync(handling, dispatch, hash);
        Check(hash.ByEvidence.OrderBy(x => x.Key).SequenceEqual(lens.ByEvidence.OrderBy(x => x.Key)),
            "Hash and Lens searches cited different sealed evidence.");
        return
        [
            "folder initial=handling.md,retired.md updated=dispatch.md,handling.md deleted=retired.md",
            .. lens.Output,
            $"refused no-history={HistoryRequired}",
            $"refused unbounded-join={HistoryRequired}",
            $"refused changed-slice={SliceChanged}",
            $"hash slice-documents={hash.Documents.Count} sealed-sections={hash.ByEvidence.Count}",
            $"lens policy-documents={lens.Policies} slice-documents={lens.Documents.Count} sealed-sections={lens.ByEvidence.Count}",
        ];
    }

    private async Task ApplyMatrixAsync(params string[] assets)
    {
        foreach (var asset in assets)
        {
            try
            {
                await matrix.ApplyAsync(await File.ReadAllTextAsync(Asset(asset)));
            }
            catch (MatrixException exception)
            {
                Console.Error.WriteLine($"Matrix asset apply failed for {asset}.");
                throw new InvalidOperationException($"Matrix refused asset {asset} (HTTP {exception.Status}, {exception.Code}).", exception);
            }
        }
    }

    private async Task SyncFolderAsync()
    {
        var job = await matrix.SyncDocumentsAsync(Folder);
        Check(job.Accepted == 1 && job.Jobs.Count == 1, "Matrix did not queue exactly one folder scan.");
    }

    private async Task<string> FolderPathAsync(string item, string phase)
    {
        var expected = Hash(await File.ReadAllBytesAsync(Path.Combine(fixtures, "folder", phase, item)));
        var path = "";
        await WaitAsync($"folder item {item}", async () =>
        {
            try
            {
                var status = await matrixManagement.DocumentStatusAsync(Folder, item);
                path = Text(status, "serverPath");
                Check(Text(status, "assetRef") == $"{Folder}@1" && Text(status, "itemId") == item
                    && path.StartsWith("workshop/policies/", StringComparison.Ordinal)
                    && path.EndsWith($"/{item}", StringComparison.Ordinal), $"Unexpected binding for {item}.");
                return Text(status.GetProperty("provenance"), "sourceVersion") == $"sha256:{expected}";
            }
            catch (MatrixException exception) when (exception.Status == 404)
            {
                return false;
            }
        });
        return path;
    }

    private async Task RequireRetiredAsync()
    {
        try
        {
            await matrixManagement.DocumentStatusAsync(Folder, "retired.md");
        }
        catch (MatrixException exception) when (exception.Status == 404)
        {
            return;
        }
        throw new InvalidOperationException("Matrix still serves the retired folder item.");
    }

    private async Task PublishAsync(string document, DateOnly date)
    {
        var job = await matrix.RunQueryDocumentAsync(document, date);
        await WaitAsync($"publication of {document} {IsoDate(date)}", async () =>
        {
            var status = await SliceStatusAsync(document, date, job);
            if (status is null)
            {
                return false;
            }
            Check(status.Refusal is null, $"Matrix refused {document}: {status.Refusal?.Code}.");
            if (!status.Published)
            {
                return false;
            }
            Check(status.Path == SlicePath(document, date), $"Unexpected path for {document} {IsoDate(date)}.");
            return true;
        });
    }

    private async Task RefusalAsync(string document, string code)
    {
        var before = await ReadSeptemberAsync();
        var expectedPath = code == SliceChanged ? SlicePath(document, September) : null;
        CheckPublication(before);
        JobAccepted job;
        try
        {
            job = await matrix.RunQueryDocumentAsync(document, September);
        }
        catch (MatrixException exception) when (exception.Code == code)
        {
            var after = await ReadSeptemberAsync();
            CheckPublication(after);
            Check(before?.JobId == after?.JobId && before?.State == after?.State,
                $"Synchronous refusal of {document} changed its latest job.");
            return;
        }
        await WaitAsync($"refusal of {document}", async () =>
        {
            var status = await SliceStatusAsync(document, September, job);
            if (status?.Refusal is not { } refusal)
            {
                return false;
            }
            Check(refusal.Code == code, $"Expected {code} for {document}, received {refusal.Code}.");
            CheckPublication(status);
            return true;
        });

        async Task<QueryDocumentSlice?> ReadSeptemberAsync() =>
            (await matrix.QueryDocumentSlicesAsync(document)).SingleOrDefault(slice => slice.Slice == September);

        void CheckPublication(QueryDocumentSlice? status)
        {
            Check(expectedPath is null
                ? status?.Published != true && status?.Path is null
                : status?.Published == true && status.Path == expectedPath,
                $"Unexpected publication after checking refusal of {document}.");
        }
    }

    private async Task<QueryDocumentSlice?> SliceStatusAsync(string document, DateOnly date, JobAccepted job)
    {
        Check(job.Accepted == 1 && job.Jobs.Count == 1, $"Matrix did not queue exactly one job for {document}.");
        return (await matrix.QueryDocumentSlicesAsync(document))
            .SingleOrDefault(slice => slice.Slice == date && slice.JobId == job.Jobs[0]);
    }

    private async Task ApplySqlAsync(string phase)
    {
        var sql = await File.ReadAllTextAsync(Path.Combine(fixtures, "postgres", phase + ".sql"));
        await using var connection = await postgres.OpenConnectionAsync();
        await using var transaction = await connection.BeginTransactionAsync();
        await using var command = new NpgsqlCommand(sql, connection, transaction);
        await command.ExecuteNonQueryAsync();
        await transaction.CommitAsync();
    }

    private async Task CreateStockTableAsync()
    {
        await dynamo.CreateTableAsync(new CreateTableRequest
        {
            TableName = StockTable,
            BillingMode = BillingMode.PAY_PER_REQUEST,
            KeySchema = [new("id", KeyType.HASH), new("revision", KeyType.RANGE)],
            AttributeDefinitions = [new("id", ScalarAttributeType.S), new("revision", ScalarAttributeType.N)],
        });
        await WaitAsync("DynamoDB fixture table", async () =>
            (await dynamo.DescribeTableAsync(StockTable)).Table.TableStatus == TableStatus.ACTIVE);
    }

    private async Task StageStockAsync(string phase)
    {
        var lines = await File.ReadAllLinesAsync(Path.Combine(fixtures, "dynamo", phase + ".csv"));
        foreach (var row in lines.Skip(2))
        {
            var fields = row.Split(',');
            await dynamo.PutItemAsync(new PutItemRequest
            {
                TableName = StockTable,
                ConditionExpression = "attribute_not_exists(#id)",
                ExpressionAttributeNames = new() { ["#id"] = "id" },
                Item = new()
                {
                    ["id"] = new() { S = fields[0] },
                    ["revision"] = new() { N = fields[1] },
                    ["units"] = new() { N = fields[2] },
                    ["recorded_on"] = new() { S = fields[3] },
                },
            });
        }
    }

    private string Asset(string name) => Path.Combine(fixtures, "assets", name + ".yaml");
    private static string SlicePath(string name, DateOnly date) =>
        $"workshop/slices/{name}/{IsoDate(date)}.md";
    private static string IsoDate(DateOnly date) => date.ToString("yyyy-MM-dd", CultureInfo.InvariantCulture);

    private static async Task WaitAsync(string description, Func<Task<bool>> condition)
    {
        var deadline = TimeProvider.System.GetUtcNow() + TimeSpan.FromMinutes(3);
        do
        {
            if (await condition())
            {
                return;
            }
            await Task.Delay(TimeSpan.FromSeconds(1));
        }
        while (TimeProvider.System.GetUtcNow() < deadline);
        throw new InvalidOperationException($"Timed out waiting for {description}.");
    }

    private static string Text(JsonElement json, string name) => json.GetProperty(name).GetString()
        ?? throw new InvalidOperationException($"Expected a value for {name}.");

    private static string Hash(byte[] bytes) => Convert.ToHexStringLower(SHA256.HashData(bytes));

    private static void Check(bool condition, string message)
    {
        if (!condition)
        {
            throw new InvalidOperationException(message);
        }
    }
}
