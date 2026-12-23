// SPDX-License-Identifier: Apache-2.0
using Ioka.Munarium.Matrix.Client;

namespace MatrixExamples;

// Run with the fixture and a configured Matrix control endpoint; root is the
// repository root. The client sends the reviewed YAML without rewriting it.
public static class DynamoDbContractExample
{
    public static async Task<int> ApplyAndVerifyAsync(
        MatrixClient client, string root, CancellationToken cancellationToken = default)
    {
        var source = Path.Combine(root, "fixtures", "dynamodb-query-document", "source.yaml");
        var contract = Path.Combine(root, "fixtures", "assets", "valid",
            "contract.dynamodb-customer-balance.yaml");
        await client.ApplyAsync(await File.ReadAllTextAsync(source, cancellationToken), cancellationToken);
        await client.ApplyAsync(await File.ReadAllTextAsync(contract, cancellationToken), cancellationToken);
        var result = await client.VerifyAsync("customer-balances", cancellationToken);
        foreach (var question in result.Questions)
            Console.WriteLine($"{question.Question}: {(question.Ok ? "passed" : "failed")}");
        return result.Failed != 0 || result.Questions.Any(question => !question.Ok) ? 3 : 0;
    }
}
