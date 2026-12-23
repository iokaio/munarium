// SPDX-License-Identifier: Apache-2.0
using System.Text.Json;
using Amazon.DynamoDBv2;
using Amazon.Runtime;
using Ioka.Munarium.Client;
using Ioka.Munarium.Matrix.Client;
using Npgsql;

if (args.Length != 2)
{
    Console.Error.WriteLine("Usage: TimeSliceEvidence <fixtures directory> <project folder root>");
    return 2;
}

try
{
    var settings = new Settings();
    using var matrix = new MatrixClient(settings.MatrixOptions(settings.MatrixRw));
    using var matrixManagement = new MatrixClient(settings.MatrixOptions(settings.MatrixMgmt));
    await using var server = ServerApiClient.Rest(settings.ServerOptions(settings.ServerRw));
    await using var serverManagement = ServerApiClient.Rest(settings.ServerOptions(settings.ServerMgmt));
    using var dynamo = new AmazonDynamoDBClient(
        new BasicAWSCredentials(settings.MatrixRw, settings.MatrixRw),
        new AmazonDynamoDBConfig { ServiceURL = settings.DynamoUrl, AuthenticationRegion = "us-east-1" });
    await using var postgres = NpgsqlDataSource.Create(settings.SourceConnection);
    using var workflow = new Workflow(args[0], args[1], settings, matrix, matrixManagement,
        server, serverManagement, dynamo, postgres);
    foreach (var line in await workflow.RunAsync())
    {
        Console.WriteLine(line);
    }

    return 0;
}
catch (MatrixException exception)
{
    Console.Error.WriteLine($"Matrix operation failed. Status {exception.Status}, refusal {exception.Code}: {exception.Detail}");
    return 1;
}
catch (Exception exception) when (exception is InvalidOperationException or JsonException
    or HttpRequestException or NpgsqlException or AmazonServiceException or IOException
    or OperationCanceledException or MunariumException)
{
    Console.Error.WriteLine(exception.Message);
    return 1;
}

internal sealed class Settings
{
    public const string Uid = "slice-demo";
    public string MatrixUrl { get; } = Environment.GetEnvironmentVariable("DEMO_MATRIX_URL") ?? "https://dynamodb:8180";
    public string ServerUrl { get; } = Environment.GetEnvironmentVariable("DEMO_SERVER_URL") ?? "https://server:8080";
    public string DynamoUrl { get; } = Environment.GetEnvironmentVariable("DEMO_DYNAMO_URL") ?? "https://tls-bridge:8000";
    public string ServerRw { get; } = Required("DEMO_SERVER_RW");
    public string ServerMgmt { get; } = Required("DEMO_SERVER_MGMT");
    public string MatrixRw { get; } = Required("DEMO_MATRIX_RW");
    public string MatrixMgmt { get; } = Required("DEMO_MATRIX_MGMT");

    public string SourceConnection { get; } = new NpgsqlConnectionStringBuilder
    {
        Host = Environment.GetEnvironmentVariable("DEMO_SOURCE_HOST") ?? "127.0.0.1",
        Port = Port("SOURCE", 18304),
        Database = "orders",
        Username = "source_admin",
        Password = Required("DEMO_SOURCE_DB_PASSWORD"),
    }.ConnectionString;

    public MatrixClientOptions MatrixOptions(string token) => new()
    {
        Endpoint = MatrixUrl,
        Token = token,
        Uid = Uid,
        CaBundleFile = Environment.GetEnvironmentVariable("MUNARIUM_CA_BUNDLE_FILE"),
    };

    public MunariumClientOptions ServerOptions(string token) => new()
    {
        CaBundleFile = Environment.GetEnvironmentVariable("MUNARIUM_CA_BUNDLE_FILE"),
        Endpoint = ServerUrl,
        Token = token,
        Uid = Uid,
        RequestTimeout = TimeSpan.FromSeconds(180),
    };

    private static int Port(string service, int fallback) =>
        int.Parse(Environment.GetEnvironmentVariable($"DEMO_{service}_PORT") ?? fallback.ToString());

    private static string Required(string name) => Environment.GetEnvironmentVariable(name)
        ?? throw new InvalidOperationException($"Missing local fixture setting {name}.");
}
