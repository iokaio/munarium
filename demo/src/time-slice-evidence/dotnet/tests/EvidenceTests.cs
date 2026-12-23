// SPDX-License-Identifier: Apache-2.0
using Xunit;

public sealed class EvidenceTests
{
    private const string FirstHash = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    private const string SecondHash = "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    [Fact]
    public void CitationsStayWithTheirSectionAcrossChunkBoundaries()
    {
        var text = $"""
            # Production

            ## stations

            Evidence: ev-stations
            Logical result hash: {FirstHash}
            ### Results

            ## orders

            Evidence: ev-orders

            Logical result hash: {SecondHash}
            """;

        var citations = Workflow.ReadCitations(text);

        Assert.Equal(new Workflow.Citation("ev-stations", FirstHash), citations["stations"]);
        Assert.Equal(new Workflow.Citation("ev-orders", SecondHash), citations["orders"]);
    }

    [Fact]
    public void ASectionCannotBorrowEvidenceFromTheNextSection()
    {
        var text = $"""
            ## stations

            ## orders

            Evidence: ev-orders
            Logical result hash: {SecondHash}
            """;

        Assert.Throws<InvalidOperationException>(() => Workflow.ReadCitations(text));
    }
}
