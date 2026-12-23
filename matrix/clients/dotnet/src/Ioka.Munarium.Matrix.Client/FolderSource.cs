// SPDX-License-Identifier: Apache-2.0
using System.Buffers.Binary;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;

namespace Ioka.Munarium.Matrix.Client;

/// <summary>An ingest target bound to a class configured in Server.</summary>
/// <remarks>Configure access level, compartments and tenant in Server. Matrix
/// cannot infer file ACLs or set Server collection policy.</remarks>
public sealed record FolderTarget(string Label, string PathPrefix, string Principal, string CredentialRef);

/// <summary>Build a folder DocumentSource for Matrix's asset endpoint.</summary>
public sealed record FolderSource
{
    public required string Name { get; init; }
    public required int Version { get; init; }
    public required string Path { get; init; }
    public required string SourceClass { get; init; }
    public required FolderTarget Target { get; init; }
    public long MaxBytes { get; init; } = 8 * 1024 * 1024;
    public IReadOnlyList<string> Include { get; init; } = [];
    public IReadOnlyList<string> Exclude { get; init; } = [];
    public IReadOnlyList<string> MediaTypes { get; init; } =
    [
        "text/plain", "text/markdown", "text/html", "text/csv", "application/json",
        "application/x-ndjson", "application/yaml", "application/xml", "application/pdf",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    ];

    /// <summary>Derive the service's stable scope without a host path.</summary>
    public static string ScopeId(string name, string path, string sourceClass)
    {
        if (string.IsNullOrEmpty(name) || string.IsNullOrEmpty(sourceClass) ||
            name.Any(char.IsControl) || sourceClass.Any(char.IsControl) ||
            string.IsNullOrEmpty(path) || path.IndexOfAny(['\\', '\0', ':']) >= 0 ||
            path.Split('/').Any(part => part is "" or "." or ".."))
            throw new ArgumentException("A folder source requires a relative path, name and class.");
        using var hash = IncrementalHash.CreateHash(HashAlgorithmName.SHA256);
        hash.AppendData("matrix-document-folder-scope@1\0"u8);
        Span<byte> size = stackalloc byte[8];
        foreach (var value in new[] { name, path, sourceClass })
        {
            var bytes = Encoding.UTF8.GetBytes(value);
            BinaryPrimitives.WriteUInt64BigEndian(size, (ulong)bytes.Length);
            hash.AppendData(size);
            hash.AppendData(bytes);
        }
        return "folder:" + Convert.ToHexStringLower(hash.GetHashAndReset());
    }

    /// <summary>Serialize JSON accepted by Matrix's YAML asset endpoint.</summary>
    public string ToJson()
    {
        if (Version < 1 || MaxBytes is < 1 or > 64 * 1024 * 1024)
            throw new ArgumentOutOfRangeException(nameof(MaxBytes), "Version and maximum size must be in range.");
        var scope = ScopeId(Name, Path, SourceClass);
        using var stream = new MemoryStream();
        using (var json = new Utf8JsonWriter(stream))
        {
            json.WriteStartObject();
            json.WriteString("apiVersion", "munarium.ioka.io/v1");
            json.WriteString("kind", "DocumentSource");
            json.WriteStartObject("metadata"); json.WriteString("name", Name); json.WriteNumber("version", Version); json.WriteEndObject();
            json.WriteStartObject("spec");
            json.WriteString("connector", "folder");
            json.WriteStartObject("connection"); json.WriteStartObject("settings"); json.WriteString("path", Path); json.WriteEndObject(); json.WriteEndObject();
            json.WriteStartObject("egress"); json.WriteStartArray("allowHosts"); json.WriteEndArray(); json.WriteEndObject();
            json.WriteStartObject("scope"); json.WriteString("id", scope);
            WriteArray(json, "include", Include); WriteArray(json, "exclude", Exclude); WriteArray(json, "mediaTypes", MediaTypes); json.WriteEndObject();
            json.WriteNumber("maxBytes", MaxBytes);
            json.WriteStartObject("serverTargets"); json.WriteStartObject(SourceClass);
            json.WriteString("label", Target.Label); json.WriteString("pathPrefix", Target.PathPrefix);
            json.WriteString("principal", Target.Principal); json.WriteString("credentialRef", Target.CredentialRef);
            json.WriteEndObject(); json.WriteEndObject();
            json.WriteString("sourceClass", SourceClass); json.WriteString("unmapped", "skip");
            json.WriteEndObject(); json.WriteEndObject();
        }
        return Encoding.UTF8.GetString(stream.ToArray());
    }

    private static void WriteArray(Utf8JsonWriter json, string name, IReadOnlyList<string> values)
    {
        json.WriteStartArray(name);
        foreach (var value in values) json.WriteStringValue(value);
        json.WriteEndArray();
    }
}
