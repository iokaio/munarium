// SPDX-License-Identifier: Apache-2.0
// Query-document declarations and slice status for Matrix's REST control API.
using System.Text.Json;
using System.Text.Json.Serialization;

namespace Ioka.Munarium.Matrix.Client;

/// <summary>A query document composed of ordered, separately sealed sections.</summary>
public sealed record QueryDocument
{
    [JsonPropertyName("apiVersion")] public string ApiVersion { get; init; } = "munarium.ioka.io/v1";
    [JsonPropertyName("kind")] public string Kind { get; init; } = "QueryDocument";
    [JsonPropertyName("metadata")] public required QueryDocumentMetadata Metadata { get; init; }
    [JsonPropertyName("spec")] public required QueryDocumentSpec Spec { get; init; }
}

public sealed record QueryDocumentMetadata
{
    [JsonPropertyName("name")] public required string Name { get; init; }
    [JsonPropertyName("version")] public required int Version { get; init; }
}

public sealed record QueryDocumentSpec
{
    [JsonPropertyName("outputPrefix")] public required string OutputPrefix { get; init; }
    [JsonPropertyName("authorizationClass")] public required QueryDocumentClass AuthorizationClass { get; init; }
    [JsonPropertyName("slices")] public required QueryDocumentDates Slices { get; init; }
    [JsonPropertyName("sections")] public required IReadOnlyList<QueryDocumentSection> Sections { get; init; }
}

public sealed record QueryDocumentClass
{
    [JsonPropertyName("accessLevel")] public required int AccessLevel { get; init; }
    [JsonPropertyName("compartments")] public required IReadOnlyList<string> Compartments { get; init; }
}

public sealed record QueryDocumentDates
{
    [JsonPropertyName("dates")] public required IReadOnlyList<DateOnly> Dates { get; init; }
}

public sealed record QueryDocumentSection
{
    [JsonPropertyName("name")] public required string Name { get; init; }
    [JsonPropertyName("contract")] public required string Contract { get; init; }
    [JsonPropertyName("sourceClass")] public required string SourceClass { get; init; }
    [JsonPropertyName("parameters")] public required IReadOnlyDictionary<string, QueryDocumentParameter> Parameters { get; init; }
}

/// <summary>A slice binding or a typed literal. Matrix validates each binding.</summary>
public sealed record QueryDocumentParameter
{
    [JsonPropertyName("slice")] public bool? Slice { get; init; }
    [JsonPropertyName("type")] public string? Type { get; init; }
    [JsonPropertyName("value")] public JsonElement? Value { get; init; }
    [JsonPropertyName("scale")] public uint? Scale { get; init; }
    [JsonPropertyName("elementType")] public string? ElementType { get; init; }

    public static QueryDocumentParameter ForSlice() => new() { Slice = true };
    public static QueryDocumentParameter Literal(string type, JsonElement value, uint? scale = null, string? elementType = null) =>
        new() { Type = type, Value = value, Scale = scale, ElementType = elementType };
    public static QueryDocumentParameter LiteralText(string type, string value, uint? scale = null) =>
        Literal(type, JsonSerializer.SerializeToElement(value, MatrixJsonContext.Default.String), scale);
}

public sealed record QueryDocumentRefusal
{
    [JsonPropertyName("class")] public string Class { get; init; } = "";
    [JsonPropertyName("code")] public string Code { get; init; } = "";
    [JsonPropertyName("message")] public string Message { get; init; } = "";
}

public sealed record QueryDocumentSlice
{
    [JsonPropertyName("slice")] public DateOnly Slice { get; init; }
    [JsonPropertyName("job_id")] public string? JobId { get; init; }
    [JsonPropertyName("state")] public string State { get; init; } = "";
    [JsonPropertyName("refusal")] public QueryDocumentRefusal? Refusal { get; init; }
    [JsonPropertyName("path")] public string? Path { get; init; }
    [JsonPropertyName("published")] public bool Published { get; init; }
}

internal sealed record QueryDocumentSliceList
{
    [JsonPropertyName("slices")] public IReadOnlyList<QueryDocumentSlice> Slices { get; init; } = [];
}

internal sealed record QueryDocumentRun
{
    [JsonPropertyName("slice")] public required DateOnly Slice { get; init; }
}
