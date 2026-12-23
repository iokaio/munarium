// SPDX-License-Identifier: Apache-2.0
package io.ioka.munarium.matrix;

import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;

/** Apply the fictional source and reviewed contract, then check verification. */
public final class DynamoDbContractExample {
    private DynamoDbContractExample() {}

    /** Root is the repository root; Matrix and the local fixture must already be running. */
    public static int applyAndVerify(MatrixClient client, Path root) throws IOException {
        client.apply(Files.readString(root.resolve("fixtures/dynamodb-query-document/source.yaml")));
        client.apply(Files.readString(root.resolve(
                "fixtures/assets/valid/contract.dynamodb-customer-balance.yaml")));
        VerifyOutcome result = client.verify("customer-balances");
        for (VerifiedQuestion question : result.questions()) {
            System.out.println(question.question() + ": " + (question.ok() ? "passed" : "failed"));
        }
        return result.failed() != 0 || result.questions().stream().anyMatch(question -> !question.ok()) ? 3 : 0;
    }
}
