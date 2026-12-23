// SPDX-License-Identifier: Apache-2.0
package io.ioka.munarium.matrix.examples;

import io.ioka.munarium.matrix.MatrixClient;
import io.ioka.munarium.matrix.QueryDocument;
import java.time.LocalDate;
import java.util.List;
import java.util.Map;

/** Configure the fictional fixture contracts before running this example. */
public final class QueryDocumentExample {
    private QueryDocumentExample() {}

    public static QueryDocument declaration() {
        var bindings = Map.<String, QueryDocument.Binding>of(
                "account_id", new QueryDocument.LiteralBinding("int64", "1"),
                "as_of", new QueryDocument.SliceBinding());
        return new QueryDocument(new QueryDocument.Metadata("fictional-pipeline-java", 1),
                new QueryDocument.Spec("reports/fictional-pipeline",
                        new QueryDocument.AuthorizationClass(0, List.of()),
                        QueryDocument.Dates.fromDates(List.of(LocalDate.of(2026, 9, 30), LocalDate.of(2026, 10, 31))),
                        List.of(new QueryDocument.Section("joined", "query-document-joined@1", "readers", bindings),
                                new QueryDocument.Section("events", "query-document-events@1", "readers", bindings))));
    }

    public static void run(MatrixClient client) {
        client.applyQueryDocument(declaration());
        System.out.println(client.runQueryDocument("fictional-pipeline-java", LocalDate.of(2026, 9, 30)).jobs());
        client.queryDocumentSlices("fictional-pipeline-java")
                .forEach(slice -> System.out.println(slice.slice() + " " + slice.state() + " " + slice.path()));
    }
}
