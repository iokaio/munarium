// SPDX-License-Identifier: Apache-2.0
package io.ioka.munarium.matrix;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotNull;

import java.nio.file.Files;
import java.nio.file.Path;
import org.junit.jupiter.api.Test;

class DynamoDbExampleTest {
    @Test
    void submitsTheFixtureAndChecksEveryQuestion() throws Exception {
        Path root = Path.of("").toAbsolutePath();
        while (root != null && !Files.exists(root.resolve("fixtures/dynamodb-query-document/source.yaml"))) {
            root = root.getParent();
        }
        assertNotNull(root);
        String source = Files.readString(root.resolve("fixtures/dynamodb-query-document/source.yaml"));
        String contract = Files.readString(root.resolve("fixtures/assets/valid/contract.dynamodb-customer-balance.yaml"));
        try (var stub = new StubMatrix(request -> request.path().equals("/v1/assets")
                ? StubMatrix.Reply.json(200, """
                        {"asset_ref":"fixture@1","kind":"QueryContract","unchanged":false}
                        """)
                : StubMatrix.Reply.json(200, """
                        {"contract":"customer-balances@1","passed":0,"failed":0,
                         "questions":[{"question":"balance","ok":false}]}
                        """)); var client = stub.client()) {
            assertEquals(3, DynamoDbContractExample.applyAndVerify(client, root));
            assertEquals(source, stub.seen().get(0).body());
            assertEquals(contract, stub.seen().get(1).body());
            assertEquals("/v1/contracts/customer-balances/verify", stub.seen().get(2).path());
        }
    }
}
