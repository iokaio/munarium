// SPDX-License-Identifier: Apache-2.0
using MatrixExamples;
using Xunit;

namespace Ioka.Munarium.Matrix.Client.Tests;

public class DynamoDbExampleTests
{
    [Fact]
    public async Task AppliesTheFixtureUnchangedAndChecksEachQuestion()
    {
        var root = new DirectoryInfo(AppContext.BaseDirectory);
        while (root is not null && !File.Exists(Path.Combine(root.FullName,
                   "fixtures", "dynamodb-query-document", "source.yaml")))
            root = root.Parent;
        Assert.NotNull(root);
        var source = await File.ReadAllTextAsync(Path.Combine(root.FullName,
            "fixtures", "dynamodb-query-document", "source.yaml"));
        var contract = await File.ReadAllTextAsync(Path.Combine(root.FullName,
            "fixtures", "assets", "valid", "contract.dynamodb-customer-balance.yaml"));
        var (client, stub) = Stub.Over(request => request.RequestUri!.AbsolutePath == "/v1/assets"
            ? Stub.Ok("""{"asset_ref":"fixture@1","kind":"QueryContract","unchanged":false}""")
            : Stub.Ok("""{"contract":"customer-balances@1","passed":0,"failed":0,"questions":[{"question":"balance","ok":false}]}"""));
        using (client)
            Assert.Equal(3, await DynamoDbContractExample.ApplyAndVerifyAsync(client, root.FullName));
        Assert.Equal(source, stub.Bodies[0]);
        Assert.Equal(contract, stub.Bodies[1]);
        Assert.Equal("/v1/contracts/customer-balances/verify", stub.Seen[2].RequestUri!.AbsolutePath);
    }
}
