// SPDX-License-Identifier: Apache-2.0
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include "quickjs.h"
#include "rows.h"

// A single reply in linear memory. Failure codes are decoded in engine.
static struct {
    uint32_t status, line, column, len;
    char data[32768];
} reply;
static int program_mode;
static JSAtom program_atom;

static void location(int line, int column) {
    reply.line = line > 0 ? line : 1;
    reply.column = column > 0 ? column : 1;
}

static _Noreturn void stop_run(uint32_t status) {
    reply.line = reply.column = reply.len = 0;
    *(volatile uint32_t *)&reply.status = status;
    __builtin_trap();
}

// The pinned interpreter supplies the parser and class IDs. adapt.py adds
// the single-function grammar and records locations in the bytecode loop.
#include "quickjs.c"

static void *checked_ptr(void *ptr, size_t n) {
    if (!ptr && n) stop_run(4);
    return ptr;
}

static void *checked_malloc(void *opaque, size_t n) {
    return checked_ptr(malloc(n), n);
}

static void *checked_calloc(void *opaque, size_t n, size_t size) {
    return checked_ptr(calloc(n, size), n && size);
}

static void *checked_realloc(void *opaque, void *ptr, size_t n) {
    return checked_ptr(realloc(ptr, n), n);
}

static const JSMallocFunctions allocator = {
    checked_calloc, checked_malloc, js_def_free, checked_realloc, js__malloc_usable_size
};

static const char *csv;
static const uint32_t *offsets;
static JSAtom *names;
static uint32_t width, count;
// Only the property layout is shared. The scratch slots transfer ownership
// of new cell values to each object and are overwritten on the next read.
static JSShape *row_shape;
static JSProperty *row_cells;

static uint32_t word(const char *ptr) {
    uint32_t value;
    memcpy(&value, ptr, sizeof value);
    return value;
}

static int seed(void *opaque, uint8_t *buf, size_t len) {
    // A fixed, nonzero seed for the atom and shape tables only.
    for (size_t i = 0; i < len; ++i) buf[i] = (uint8_t)(i * 73 + 17);
    return 0;
}

// The host has validated every record with the paging parser. Decode only
// the selected record, without constructing a second table or caching rows.
static JSValue read_row(JSContext *ctx, JSValueConst self, int argc, JSValueConst *argv) {
    uint32_t index;
    if (!argc || JS_ToUint32(ctx, &index, argv[0]) || index >= count)
        return JS_UNDEFINED;
    const char *p = csv + offsets[index], *end = csv + offsets[index + 1];
    JSValue obj = row_shape ? JS_UNDEFINED : JS_NewObjectProto(ctx, JS_NULL);
    if (JS_IsException(obj)) stop_run(4);
    for (uint32_t i = 0; i < width; ++i) {
        bool quoted = p < end && *p == '"';
        const char *start = p + quoted;
        p = start;
        char *scratch = NULL;
        size_t n = 0;
        if (quoted) {
            while (p < end) {
                if (*p == '"') {
                    if (p + 1 == end || p[1] != '"') break;
                    if (!scratch) {
                        scratch = malloc(end - start);
                        if (!scratch) stop_run(4);
                        n = p - start;
                        memcpy(scratch, start, n);
                    }
                    ++p;
                }
                if (scratch) scratch[n++] = *p;
                ++p;
            }
        } else {
            while (p < end && *p != ',' && *p != '\r' && *p != '\n') ++p;
        }
        JSValue cell = scratch ? JS_NewStringLen(ctx, scratch, n)
            : !quoted && p == start ? JS_NULL : JS_NewStringLen(ctx, start, p - start);
        free(scratch);
        if (JS_IsException(cell)) stop_run(4);
        if (row_shape) {
            row_cells[i].u.value = cell;
        } else if (JS_DefinePropertyValue(ctx, obj, names[i], cell, JS_PROP_ENUMERABLE) < 0) {
            stop_run(4);
        }
        if (quoted) ++p;
        if (p < end && *p == ',') ++p;
    }
    if (row_shape) {
        obj = JS_NewObjectFromShape(ctx, js_dup_shape(row_shape), JS_CLASS_OBJECT, row_cells);
        if (JS_IsException(obj)) stop_run(4);
    } else {
        // Every manifest atom must have one enumerable data slot, in order.
        JSShape *shape = JS_VALUE_GET_OBJ(obj)->shape;
        if (shape->prop_count != width) stop_run(8);
        JSShapeProperty *props = get_shape_prop(shape);
        for (uint32_t i = 0; i < width; ++i)
            if (props[i].atom != names[i] || props[i].flags != JS_PROP_ENUMERABLE) stop_run(8);
        row_shape = js_dup_shape(shape);
        row_cells = calloc(width, sizeof *row_cells);
        if (!row_cells) stop_run(4);
    }
    if (JS_PreventExtensions(ctx, obj) < 0) stop_run(4);
    return obj;
}

static void append_bytes(const char *p, size_t n) {
    if (n > sizeof reply.data - reply.len) stop_run(3);
    memcpy(reply.data + reply.len, p, n);
    reply.len += n;
}

// Serialize primitive values only with QuickJS. Its ordinary JSON.stringify
// would silently drop invalid members and invoke user-defined toJSON methods.
static void scalar(JSContext *ctx, JSValueConst v) {
    if (JS_IsString(v) && string_rope_get_len(v) > sizeof reply.data)
        stop_run(3);
    JSValue text = JS_JSONStringify(ctx, v, JS_UNDEFINED, JS_UNDEFINED);
    if (JS_IsException(text) || !JS_IsString(text)) stop_run(6);
    size_t n;
    const char *bytes = JS_ToCStringLen(ctx, &n, text);
    if (!bytes) stop_run(4);
    append_bytes(bytes, n);
    JS_FreeCString(ctx, bytes);
    JS_FreeValue(ctx, text);
}

static void encode(JSContext *ctx, JSValueConst v, void **ancestors, unsigned depth) {
    if (JS_IsString(v) || JS_IsNull(v) || JS_IsBool(v) || JS_IsNumber(v)) {
        double d;
        if (JS_IsNumber(v) && (JS_ToFloat64(ctx, &d, v) || !isfinite(d))) stop_run(6);
        scalar(ctx, v);
        return;
    }
    JSClassID id = JS_GetClassID(v);
    bool array = id == JS_CLASS_ARRAY;
    if (!array && id != JS_CLASS_OBJECT) stop_run(6);
    if (depth == 64) stop_run(7);
    for (unsigned i = 0; i < depth; ++i)
        if (ancestors[i] == JS_VALUE_GET_PTR(v)) stop_run(6);
    ancestors[depth] = JS_VALUE_GET_PTR(v);
    JSPropertyEnum *keys;
    uint32_t n;
    if (JS_GetOwnPropertyNames(ctx, &keys, &n, v, JS_GPN_STRING_MASK | JS_GPN_SYMBOL_MASK))
        stop_run(6);
    if (array) {
        JSValue length = JS_GetProperty(ctx, v, JS_ATOM_length);
        uint32_t len;
        if (JS_ToUint32(ctx, &len, length) || len != n - 1) stop_run(6);
        JS_FreeValue(ctx, length);
    }
    append_bytes(array ? "[" : "{", 1);
    uint32_t seen = 0;
    for (uint32_t i = 0; i < n; ++i) {
        JSAtom key = keys[i].atom;
        if (array && key == JS_ATOM_length) continue;
        if (array && key != __JS_AtomFromUInt32(seen)) stop_run(6);
        if (seen++) append_bytes(",", 1);
        JSPropertyDescriptor desc;
        if (JS_GetOwnProperty(ctx, &desc, v, key) != 1 ||
            (desc.flags & JS_PROP_GETSET) || !(desc.flags & JS_PROP_ENUMERABLE))
            stop_run(6);
        if (!array) {
            JSValue k = JS_AtomToValue(ctx, key);
            if (!JS_IsString(k)) stop_run(6);
            scalar(ctx, k);
            JS_FreeValue(ctx, k);
            append_bytes(":", 1);
        }
        encode(ctx, desc.value, ancestors, depth + 1);
        JS_FreeValue(ctx, desc.value);
    }
    JS_FreePropertyEnum(ctx, keys, n);
    append_bytes(array ? "]" : "}", 1);
}

static JSValue data_field(JSContext *ctx, JSValueConst obj, JSAtom key) {
    JSValue p = JS_DupValue(ctx, obj);
    for (int depth = 0; depth < 64 && JS_IsObject(p); ++depth) {
        JSClassID id = JS_GetClassID(p);
        if (id != JS_CLASS_OBJECT && id != JS_CLASS_ERROR) break;
        JSPropertyDescriptor d;
        int found = JS_GetOwnProperty(ctx, &d, p, key);
        if (found < 0 || (found && (d.flags & JS_PROP_GETSET))) break;
        if (found) return d.value;
        p = JS_GetPrototype(ctx, p);
    }
    return JS_UNDEFINED;
}

static void detail(JSContext *ctx, JSValueConst value) {
    if (!JS_IsString(value)) return;
    size_t n;
    const char *p = JS_ToCStringLen(ctx, &n, value);
    if (!p) return;
    if (n > 1024 - reply.len) n = 1024 - reply.len;
    while (n && (p[n] & 0xc0) == 0x80) --n;
    for (size_t i = 0; i < n; ++i) {
        reply.data[reply.len++] = (unsigned char)p[i] < 32 ? ' ' : p[i];
    }
}

__attribute__((export_name("response"))) void *response(void) { return &reply; }
__attribute__((export_name("allocate"))) void *allocate(uint32_t size) { return malloc(size); }

// Input is little-endian. Count, width, program size, count+1 offsets,
// length-prefixed names, NUL-terminated program, then the original CSV.
__attribute__((export_name("execute"))) void execute(const char *input) {
    JSRuntimeOptions opts = {.version = JS_RUNTIME_OPTIONS_VERSION, .malloc_functions = &allocator, .random_bytes = seed};
    JSRuntime *rt = JS_NewRuntime3(&opts);
    if (!rt) stop_run(4);
    JS_SetMaxStackSize(rt, 512 * 1024);
    JSContext *ctx = JS_NewContextRaw(rt);
    if (!ctx || JS_AddIntrinsicBaseObjects(ctx) || JS_AddIntrinsicEval(ctx) ||
        JS_AddIntrinsicRegExp(ctx) || JS_AddIntrinsicJSON(ctx) ||
        JS_AddIntrinsicMapSet(ctx) || JS_AddIntrinsicTypedArrays(ctx)) stop_run(8);
    count = word(input);
    width = word(input + 4);
    uint32_t size = word(input + 8);
    offsets = (const uint32_t *)(input + 12);
    const char *p = (const char *)(offsets + count + 1);
    names = calloc(width, sizeof(JSAtom));
    if (!names) stop_run(4);
    for (uint32_t i = 0; i < width; ++i) {
        uint32_t len = word(p);
        names[i] = JS_NewAtomLen(ctx, p + 4, len);
        if (!names[i]) stop_run(4);
        p += 4 + len;
    }
    csv = p + size + 1;
    int flags = JS_EVAL_TYPE_GLOBAL | JS_EVAL_FLAG_STRICT;
    JSValue setup = JS_Eval(ctx, bootstrap, sizeof bootstrap - 1, "bootstrap", flags);
    JSValue args[] = {JS_NewCFunction(ctx, read_row, "read", 1), JS_NewUint32(ctx, count)};
    if (JS_IsException(setup)) stop_run(8);
    JSValue rows = JS_Call(ctx, setup, JS_UNDEFINED, 2, args);
    if (JS_IsException(rows)) stop_run(8);
    program_atom = JS_NewAtom(ctx, "program");
    program_mode = 1;
    JSValue fn = JS_Eval(ctx, p, size, "program", flags);
    ctx->eval_internal = NULL;
    JSValue result = JS_IsException(fn) ? fn : JS_Call(ctx, fn, JS_UNDEFINED, 1, &rows);
    if (JS_IsException(result)) {
        reply.status = JS_IsException(fn) ? 1 : 2;
        JSValue error = JS_GetException(ctx);
        detail(ctx, data_field(ctx, error, JS_ATOM_name));
        if (reply.len && reply.len < 1022) append_bytes(": ", 2);
        if (JS_IsNumber(error) || JS_IsBool(error)) error = JS_ToString(ctx, error);
        detail(ctx, JS_IsString(error) ? error : data_field(ctx, error, JS_ATOM_message));
        return;
    }
    reply.line = reply.column = 0;
    void *ancestors[64];
    encode(ctx, result, ancestors, 0);
}
