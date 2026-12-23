// SPDX-License-Identifier: Apache-2.0
package io.ioka.munarium.matrix;

import com.fasterxml.jackson.core.JsonProcessingException;
import com.fasterxml.jackson.databind.node.ObjectNode;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.util.HexFormat;
import java.util.List;

/** A folder asset bound to a Server-configured class and ingest target. */
public record FolderSource(
        String name, int version, String path, String sourceClass, FolderTarget target,
        long maxBytes, List<String> include, List<String> exclude, List<String> mediaTypes) {

    /** Configure access level, compartments and tenant in Server for this target. */
    public record FolderTarget(String label, String pathPrefix, String principal, String credentialRef) {}

    public static final List<String> DEFAULT_MEDIA_TYPES = List.of(
            "text/plain", "text/markdown", "text/html", "text/csv", "application/json",
            "application/x-ndjson", "application/yaml", "application/xml", "application/pdf",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document");

    public FolderSource(String name, int version, String path, String sourceClass, FolderTarget target) {
        this(name, version, path, sourceClass, target, 8 * 1024 * 1024L, List.of(), List.of(), DEFAULT_MEDIA_TYPES);
    }

    /** Compute the same scope as Matrix without an absolute host path. */
    public static String scopeId(String name, String path, String sourceClass) {
        if (name == null || name.isEmpty() || sourceClass == null || sourceClass.isEmpty()
                || name.codePoints().anyMatch(Character::isISOControl)
                || sourceClass.codePoints().anyMatch(Character::isISOControl)
                || path == null || path.isEmpty() || path.indexOf('\\') >= 0
                || path.indexOf('\0') >= 0 || path.indexOf(':') >= 0) {
            throw new IllegalArgumentException("a folder source requires a relative path, name and class");
        }
        for (String segment : path.split("/", -1)) {
            if (segment.isEmpty() || segment.equals(".") || segment.equals("..")) {
                throw new IllegalArgumentException("invalid relative folder path");
            }
        }
        try {
            MessageDigest digest = MessageDigest.getInstance("SHA-256");
            digest.update("matrix-document-folder-scope@1\0".getBytes(StandardCharsets.UTF_8));
            for (String value : List.of(name, path, sourceClass)) {
                byte[] bytes = value.getBytes(StandardCharsets.UTF_8);
                digest.update(ByteBuffer.allocate(Long.BYTES).putLong(bytes.length).array());
                digest.update(bytes);
            }
            return "folder:" + HexFormat.of().formatHex(digest.digest());
        } catch (NoSuchAlgorithmException e) {
            throw new IllegalStateException("SHA-256 is unavailable", e);
        }
    }

    /** Return JSON accepted by Matrix's YAML asset endpoint. */
    public String toJson() {
        if (version < 1 || maxBytes < 1 || maxBytes > 64 * 1024 * 1024L) {
            throw new IllegalArgumentException("version or maximum byte size out of range");
        }
        var root = MatrixJson.MAPPER.createObjectNode();
        root.put("apiVersion", "munarium.ioka.io/v1");
        root.put("kind", "DocumentSource");
        root.putObject("metadata").put("name", name).put("version", version);
        var spec = root.putObject("spec");
        spec.put("connector", "folder");
        spec.putObject("connection").putObject("settings").put("path", path);
        spec.putObject("egress").putArray("allowHosts");
        var scope = spec.putObject("scope");
        scope.put("id", scopeId(name, path, sourceClass));
        array(scope, "include", include);
        array(scope, "exclude", exclude);
        array(scope, "mediaTypes", mediaTypes);
        spec.put("maxBytes", maxBytes);
        var dest = spec.putObject("serverTargets").putObject(sourceClass);
        dest.put("label", target.label()).put("pathPrefix", target.pathPrefix())
                .put("principal", target.principal()).put("credentialRef", target.credentialRef());
        spec.put("sourceClass", sourceClass);
        spec.put("unmapped", "skip");
        try {
            return MatrixJson.MAPPER.writeValueAsString(root);
        } catch (JsonProcessingException e) {
            throw new IllegalStateException("folder asset could not be serialized", e);
        }
    }

    private static void array(ObjectNode node, String key, List<String> values) {
        var array = node.putArray(key);
        values.forEach(array::add);
    }
}
