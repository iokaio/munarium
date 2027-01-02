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

// A row is an object of this class, the first after those of the interpreter.
// All rows share the layout of the plain object they stand for. It gives the
// names, their order and their flags.
#define row_class JS_CLASS_INIT_COUNT
struct row_cells;
struct JSString;
static struct JSShape *row_layout;
// Shorter ways of the interpreter to a row, described where they are defined.
static JSValue row_get(JSContext *ctx, JSValueConst row, JSAtom name, JSValueConst self);
static JSValue read_key(JSContext *ctx, JSValueConst row, JSValueConst key);
static JSValue list_row(JSContext *ctx, JSValueConst row, int kind);
static void enumerate_row(JSContext *ctx, JSValueConst row, struct JSObject *iterator);
static bool keep_string(struct JSString *string);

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

// Values read from a row that is no longer the last one read. Few values have
// sorted columns after the values. Otherwise there is one slot per column.
struct row_cells {
    uint32_t used, room;
    JSValue value[];
};

// The scan position in the record read last. The starts of its cells from
// first to next are known. It is found by record number and never by object.
static struct {
    uint32_t index, first, next;
} scan = {.index = UINT32_MAX};
static uint32_t *starts;
// The start of every 32nd cell of each record that find_cell has passed, or 0.
// From there it scans at most 32 cells of a record a second time.
enum { BLOCK = 32 };
static uint32_t *marks, blocks;

// Values of the row object read last. They move into the object when another
// row is read. If the program drops the row first, its finalizer releases
// them. Nothing between these places creates an object, so none is collected.
static struct {
    JSObject *row;
    uint32_t used;
    bool ahead;
} last;
static JSValue *fresh;
static uint32_t *fresh_columns;
// The program read every cell of a row. All cells of the next one are then
// read ahead in one pass. The value of every 32nd column is held back until
// the program asks for it. If it does not ask for all of these, it uses only
// a part of the row, and the values read ahead are neither kept nor repeated.
static bool whole;
static JSValue *held;
// The string that last selected each column with r[key], and the next guess.
static JSValue *keys;
static uint32_t next_key;
// Object.keys of every row, the columns in that order, and for-in's layout.
static JSValue *listed_names;
static uint32_t *listed_columns;
static JSValue *listed_values;
static bool reordered;
static JSShape *listed_layout;
// Most cells of a wide table are short. One string for each ASCII character,
// and one for each cell of two bytes that the program has read.
static JSValue single[128], *pairs;

struct cell {
    const char *text;
    size_t size;
    bool quoted, doubled;
};

// Bytes that end an unquoted cell, and ASCII that can be one on its own.
static const bool ends[256] = {[','] = true, ['\r'] = true, ['\n'] = true};
static bool alone[256];

// The host has validated every record with the paging parser. All reads stay
// within the record even so. Return the start of the next cell.
static inline const char *scan_cell(const char *p, const char *end, struct cell *cell) {
    cell->quoted = p < end && *p == '"';
    cell->doubled = false;
    if (cell->quoted) {
        cell->text = ++p;
        for (;; p += 2, cell->doubled = true) {
            while (p < end && *p != '"') ++p;
            if (end - p < 2 || p[1] != '"') break;
        }
        cell->size = p - cell->text;
        if (p < end) ++p;
    } else {
        cell->text = p;
        while (p < end && !ends[(uint8_t)*p]) ++p;
        cell->size = p - cell->text;
    }
    return p < end && *p == ',' ? p + 1 : p;
}

static uint64_t equal_bytes(uint64_t word, char c) {
    const uint64_t low = 0x7f7f7f7f7f7f7f7f;
    word ^= 0x0101010101010101 * (uint64_t)c;
    return ~(((word & low) + low) | word | low);
}

// Skip n cells from the start of a cell. Eight bytes without a quote are
// either inside an unquoted cell or hold whole ones, so their commas count.
static const char *skip_cells(const char *p, const char *end, uint32_t n) {
    const char *start = p;
    while (n) {
        uint64_t bytes;
        while (end - p >= 8) {
            memcpy(&bytes, p, 8);
            if (equal_bytes(bytes, '"')) break;
            bytes = equal_bytes(bytes, ',');
            uint32_t commas = __builtin_popcountll(bytes);
            if (commas >= n) {
                while (--n) bytes &= bytes - 1;
                return p + __builtin_ctzll(bytes) / 8 + 1;
            }
            n -= commas;
            p += 8;
        }
        if (p == start || p[-1] == ',') {
            struct cell cell;
            p = scan_cell(p, end, &cell);
        } else {
            while (p < end && !ends[(uint8_t)*p]) ++p;
            if (p < end && *p == ',') ++p;
        }
        start = p;
        --n;
    }
    return p;
}

// Freed strings with room for 8 bytes, for the next cells. Most programs drop
// the cells of a row before they read the next one.
static JSString *spare;
static uint32_t spares;

static inline uint8_t block_class(JSString *string) {
    return container_of(string, JSMallocBlockHeader, user_data)->block_size_idx;
}

static bool keep_string(JSString *string) {
    if (!spares || block_class(string) != block_class(JS_VALUE_GET_STRING(single[0]))) return false;
    --spares;
    string->first_weak_ref = (void *)spare;
    spare = string;
    return true;
}

// Room for up to 8 or 16 bytes.
static inline JSString *short_string(JSContext *ctx, size_t size) {
    if (size > 8) return js_alloc_string(ctx, 15, 0);
    JSString *string = spare;
    if (!string) return js_alloc_string(ctx, 7, 0);
    ++spares;
    spare = (void *)string->first_weak_ref;
    string->first_weak_ref = NULL;
    string->hash = 0;
    JS_REF_COUNT(string) = 1;
    return string;
}

// A string from valid UTF-8. Cells of up to eight bytes are common enough to
// need a shorter way than the general conversion. It gives the same string.
static JSValue new_string(JSContext *ctx, const char *text, size_t size) {
    if (size - 1 >= 8) {
        JSValue value = JS_NewStringLen(ctx, text, size);
        if (JS_IsException(value)) stop_run(4);
        return value;
    }
    uint64_t bytes = 0;
    for (size_t i = size; i--;) bytes = bytes << 8 | (uint8_t)text[i];
    uint16_t units[8] = {0};
    uint32_t n = 0, all = 0;
    if (!(bytes & 0x8080808080808080)) {
        if (size == 1) return js_dup(single[bytes]);
        n = size;
    } else {
        bytes = 0;
        for (size_t i = 0; i < size;) {
            uint32_t c = (uint8_t)text[i++];
            if (c >= 0x80) {
                int more = c >= 0xf0 ? 3 : c >= 0xe0 ? 2 : 1;
                for (c &= 0x3f >> more; more && i < size; --more) c = c << 6 | (text[i++] & 0x3f);
            }
            if (c > 0xffff) {
                units[n++] = get_hi_surrogate(c);
                c = get_lo_surrogate(c);
            }
            all |= c;
            bytes |= (uint64_t)(c & 0xff) << 8 * n;
            units[n++] = c;
        }
    }
    bool wide = all > 0xff;
    JSString *string = short_string(ctx, wide ? 2 * n : n + 1);
    string->len = n;
    string->is_wide_char = wide;
    uint8_t *to = (uint8_t *)(string + 1);
    if (!wide) {
        memcpy(to, &bytes, 8);
        to[n] = 0;
    } else if (n <= 4) {
        memcpy(to, units, 8);
    } else {
        memcpy(to, units, 16);
    }
    return JS_MKPTR(JS_TAG_STRING, string);
}

static JSValue text_value(JSContext *ctx, const struct cell *cell) {
    if (cell->doubled) {
        char few[32], *text = cell->size > sizeof few ? js_malloc(ctx, cell->size) : few;
        size_t n = 0;
        for (size_t i = 0; i < cell->size; ++i) {
            text[n++] = cell->text[i];
            if (cell->text[i] == '"') ++i;
        }
        JSValue value = new_string(ctx, text, n);
        if (text != few) js_free(ctx, text);
        return value;
    }
    if (cell->size != 2) return new_string(ctx, cell->text, cell->size);
    JSValue *pair = pairs + ((uint8_t)cell->text[0] << 8 | (uint8_t)cell->text[1]);
    if (JS_IsNull(*pair)) *pair = new_string(ctx, cell->text, 2);
    return js_dup(*pair);
}

static inline JSValue cell_value(JSContext *ctx, const struct cell *cell) {
    if (cell->size == 1 && !(*cell->text & 0x80)) return js_dup(single[(int)*cell->text]);
    return cell->size || cell->quoted ? text_value(ctx, cell) : JS_NULL;
}

static uint32_t *row_columns(struct row_cells *cells) {
    return (uint32_t *)(cells->value + cells->room);
}

// The position of the first kept column that is not before this one.
static uint32_t kept_position(struct row_cells *cells, uint32_t column) {
    const uint32_t *columns = row_columns(cells);
    uint32_t low = 0, high = cells->used;
    while (low < high) {
        uint32_t middle = (low + high) / 2;
        if (columns[middle] < column) low = middle + 1;
        else high = middle;
    }
    return low;
}

static JSValue *kept_cell(struct row_cells *cells, uint32_t column) {
    if (cells->room == width)
        return JS_IsUninitialized(cells->value[column]) ? NULL : &cells->value[column];
    uint32_t i = kept_position(cells, column);
    return i < cells->used && row_columns(cells)[i] == column ? &cells->value[i] : NULL;
}

static void drop_cells(JSRuntime *rt, JSObject *row) {
    struct row_cells *cells = row->u.row.cells;
    row->u.row.cells = NULL;
    if (!cells) return;
    uint32_t n = cells->room == width ? width : cells->used;
    for (uint32_t i = 0; i < n; ++i) JS_FreeValueRT(rt, cells->value[i]);
    js_free_rt(rt, cells);
}

static void drop_fresh(JSRuntime *rt) {
    if (last.ahead)
        for (uint32_t i = 0; i < width; i += BLOCK)
            if (JS_IsUninitialized(fresh[i])) fresh[i] = held[i / BLOCK];
    whole = !last.ahead && last.used == width;
    bool all = whole || last.ahead;
    for (uint32_t i = 0; i < (all ? width : last.used); ++i) {
        uint32_t column = all ? i : fresh_columns[i];
        JS_FreeValueRT(rt, fresh[column]);
        fresh[column] = JS_UNINITIALIZED;
    }
    last.ahead = false;
    last.used = 0;
    last.row = NULL;
}

static void row_finalizer(JSRuntime *rt, JSValueConst value) {
    JSObject *row = JS_VALUE_GET_OBJ(value);
    if (last.row == row) drop_fresh(rt);
    drop_cells(rt, row);
}

static struct row_cells *more_room(JSContext *ctx, struct row_cells *old, uint32_t need) {
    uint32_t room = max_int(need, old ? 2 * old->room : 1);
    bool all = room >= (width + 3) / 4 || width <= 16;
    if (all) room = width;
    struct row_cells *cells = js_malloc(ctx, sizeof *cells + room * (sizeof(JSValue) + (all ? 0 : 4)));
    cells->used = old ? old->used : 0;
    cells->room = room;
    if (all)
        for (uint32_t i = 0; i < width; ++i) cells->value[i] = JS_UNINITIALIZED;
    for (uint32_t i = 0; i < cells->used; ++i) {
        if (!all) row_columns(cells)[i] = row_columns(old)[i];
        cells->value[all ? row_columns(old)[i] : i] = old->value[i];
    }
    js_free(ctx, old);
    return cells;
}

// Another row is about to be read. Move the values into the row they are from.
static void keep_fresh(JSContext *ctx) {
    JSObject *row = last.row;
    struct row_cells *cells = row->u.row.cells;
    if (last.ahead) {
        drop_fresh(ctx->rt);
        return;
    }
    whole = last.used == width;
    if (last.used && (!cells || (cells->room != width && cells->room - cells->used < last.used)))
        row->u.row.cells = cells = more_room(ctx, cells, (cells ? cells->used : 0) + last.used);
    for (uint32_t i = 0; i < last.used; ++i) {
        uint32_t column = whole ? i : fresh_columns[i], at = column;
        if (cells->room != width) {
            uint32_t *columns = row_columns(cells);
            at = kept_position(cells, column);
            for (uint32_t j = cells->used; j > at; --j) {
                columns[j] = columns[j - 1];
                cells->value[j] = cells->value[j - 1];
            }
            columns[at] = column;
        }
        ++cells->used;
        cells->value[at] = fresh[column];
        fresh[column] = JS_UNINITIALIZED;
    }
    last.used = 0;
    last.row = NULL;
}

// Find the start of a cell, scanning on from the nearest known start.
static void find_cell(uint32_t index, uint32_t column) {
    uint32_t *row_marks = marks + (size_t)index * blocks;
    if (scan.index != index) {
        scan.index = index;
        scan.first = scan.next = 0;
        starts[0] = offsets[index];
    }
    if (column >= scan.first && column <= scan.next) return;
    uint32_t known = column < scan.first ? 0 : scan.next, block = column / BLOCK;
    while (block * BLOCK > known && !row_marks[block - 1]) --block;
    if (block * BLOCK > known) {
        known = block * BLOCK;
        scan.first = scan.next = known;
        starts[known] = row_marks[block - 1];
    } else if (column < scan.first) {
        scan.first = scan.next = 0;
        starts[0] = offsets[index];
    }
    const char *p = csv + starts[scan.next], *end = csv + offsets[index + 1];
    // Whole blocks leave only a mark. The starts of the last cells are kept.
    for (uint32_t next = scan.next; next / BLOCK < column / BLOCK;) {
        uint32_t n = BLOCK - next % BLOCK;
        p = skip_cells(p, end, n);
        next += n;
        row_marks[next / BLOCK - 1] = starts[next] = p - csv;
        scan.first = scan.next = next;
    }
    struct cell cell;
    while (scan.next < column) {
        p = scan_cell(p, end, &cell);
        starts[++scan.next] = p - csv;
    }
}

// Read a record in one pass, without moving the scan position.
static void read_cells(JSContext *ctx, uint32_t index, JSValue *values) {
    const char *p = csv + offsets[index], *end = csv + offsets[index + 1];
    for (uint32_t i = 0; i < width; ++i) {
        // Most cells of a full table with many columns are this short.
        if (end - p > 1 && p[1] == ',' && alone[(uint8_t)*p]) {
            values[i] = js_dup(single[(int)*p]);
            p += 2;
            continue;
        }
        struct cell cell;
        p = scan_cell(p, end, &cell);
        values[i] = cell_value(ctx, &cell);
    }
}

static inline JSValue read_cell(JSContext *ctx, JSObject *row, uint32_t column) {
    if (last.row == row && !JS_IsUninitialized(fresh[column])) return js_dup(fresh[column]);
    if (row->u.row.cells) {
        JSValue *kept = kept_cell(row->u.row.cells, column);
        if (kept) return js_dup(*kept);
    }
    uint32_t index = row->u.row.index;
    if (last.row && last.row != row) keep_fresh(ctx);
    if (whole && !last.row && !row->u.row.cells) {
        read_cells(ctx, index, fresh);
        last.row = row;
        last.ahead = true;
        for (uint32_t i = 0; i < width; i += BLOCK) {
            held[i / BLOCK] = fresh[i];
            fresh[i] = JS_UNINITIALIZED;
        }
        if (column % BLOCK) return js_dup(fresh[column]);
    }
    if (last.ahead) {
        fresh[column] = held[column / BLOCK];
        if (++last.used > (width - 1) / BLOCK) {
            last.ahead = false;
            last.used = width;
        }
        return js_dup(fresh[column]);
    }
    last.row = row;
    if (scan.index != index || scan.next != column) find_cell(index, column);
    struct cell cell;
    const char *p = scan_cell(csv + starts[column], csv + offsets[index + 1], &cell);
    if (scan.next == column && column + 1 < width) {
        starts[++scan.next] = p - csv;
        if (!(scan.next % BLOCK)) marks[(size_t)index * blocks + scan.next / BLOCK - 1] = p - csv;
    }
    JSValue value = cell_value(ctx, &cell);
    fresh[column] = value;
    fresh_columns[last.used++] = column;
    return js_dup(value);
}

// The column with this name, or width. Programs mostly read in column order.
static uint32_t find_column(JSAtom name) {
    static uint32_t guess;
    if (guess < width && names[guess] == name) return guess++;
    JSShapeProperty *props = get_shape_prop(row_layout);
    uint32_t i = prop_hash_end(row_layout)[-(intptr_t)hash_atom(name, row_layout->prop_hash_mask,
                                                               row_layout->prop_hash_seed) - 1];
    while (i && props[i - 1].atom != name) i = props[i - 1].hash_next;
    if (!i) return width;
    guess = i;
    return i - 1;
}

// r[key] with a string. A program that loops over the names uses the same
// strings for every row, so the position follows from the string itself.
static JSValue read_key(JSContext *ctx, JSValueConst row, JSValueConst key) {
    uint32_t column = next_key;
    if (JS_VALUE_GET_PTR(keys[column]) != JS_VALUE_GET_PTR(key)) {
        JSAtom name = JS_ValueToAtom(ctx, key);
        column = find_column(name);
        JS_FreeAtom(ctx, name);
        if (column == width) return JS_UNDEFINED;
        set_value(ctx, &keys[column], js_dup(key));
    }
    next_key = column + 1 < width ? column + 1 : 0;
    return read_cell(ctx, JS_VALUE_GET_OBJ(row), column);
}

static int row_own_property(JSContext *ctx, JSPropertyDescriptor *desc, JSValueConst obj, JSAtom name) {
    uint32_t column = find_column(name);
    if (column == width) return false;
    if (desc) {
        desc->flags = JS_PROP_ENUMERABLE;
        desc->getter = desc->setter = JS_UNDEFINED;
        desc->value = read_cell(ctx, JS_VALUE_GET_OBJ(obj), column);
    }
    return true;
}

static JSValue row_get(JSContext *ctx, JSValueConst obj, JSAtom name, JSValueConst self) {
    uint32_t column = find_column(name);
    return column == width ? JS_UNDEFINED : read_cell(ctx, JS_VALUE_GET_OBJ(obj), column);
}

static int row_delete(JSContext *ctx, JSValueConst obj, JSAtom name) {
    return find_column(name) == width;
}

// Programs rarely redefine or freeze a row. Turn it into the plain object it
// stands for, and let the interpreter apply its rules to that.
static int row_define(JSContext *ctx, JSValueConst obj, JSAtom name, JSValueConst value,
                      JSValueConst getter, JSValueConst setter, int flags) {
    JSObject *row = JS_VALUE_GET_OBJ(obj);
    JSProperty *props = js_malloc(ctx, sizeof *props * row_layout->prop_size);
    for (uint32_t i = 0; i < width; ++i) props[i].u.value = read_cell(ctx, row, i);
    if (last.row == row) drop_fresh(ctx->rt);
    drop_cells(ctx->rt, row);
    js_free(ctx, row->prop);
    row->prop = props;
    js_free_shape(ctx->rt, row->shape);
    row->shape = js_dup_shape(row_layout);
    row->class_id = JS_CLASS_OBJECT;
    row->is_exotic = 0;
    return JS_DefineProperty(ctx, obj, name, value, getter, setter, flags);
}

static JSClassExoticMethods row_methods = {
    .get_own_property = row_own_property,
    .delete_property = row_delete,
    .define_own_property = row_define,
    .get_property = row_get,
};
static const JSClassDef row_def = {"Object", .finalizer = row_finalizer, .exotic = &row_methods};

static void list_names(JSContext *ctx, JSValueConst row) {
    JSPropertyEnum *found;
    uint32_t n;
    if (JS_GetOwnPropertyNames(ctx, &found, &n, row, JS_GPN_STRING_MASK) || n != width) stop_run(8);
    listed_names = js_malloc(ctx, width * sizeof *listed_names);
    listed_columns = js_malloc(ctx, width * sizeof *listed_columns);
    listed_values = js_malloc(ctx, width * sizeof *listed_values);
    for (uint32_t i = 0; i < width; ++i) {
        listed_names[i] = JS_AtomToValue(ctx, found[i].atom);
        if (JS_IsException(listed_names[i])) stop_run(4);
        listed_columns[i] = find_column(found[i].atom);
        reordered |= listed_columns[i] != i;
    }
    JS_FreePropertyEnum(ctx, found, n);
}

// Object.keys, Object.values or Object.entries of a row. The first time, a row
// with few values at hand is read in one pass that keeps none in the row.
static JSValue list_row(JSContext *ctx, JSValueConst object, int kind) {
    if (!listed_names) list_names(ctx, object);
    JSValue list = js_allocate_fast_array(ctx, width);
    if (JS_IsException(list)) stop_run(4);
    JSValue *items = JS_VALUE_GET_OBJ(list)->u.array.u.values;
    if (kind == JS_ITERATOR_KIND_KEY) {
        for (uint32_t i = 0; i < width; ++i) items[i] = js_dup(listed_names[i]);
        return list;
    }
    JSObject *row = JS_VALUE_GET_OBJ(object);
    if (row->u.row.listed || row->u.row.cells || (last.row == row && last.used > width / 4)) {
        for (uint32_t i = 0; i < width; ++i) items[i] = read_cell(ctx, row, listed_columns[i]);
    } else {
        row->u.row.listed = true;
        read_cells(ctx, row->u.row.index, items);
        if (reordered) {
            memcpy(listed_values, items, width * sizeof *items);
            for (uint32_t i = 0; i < width; ++i) items[i] = listed_values[listed_columns[i]];
        }
    }
    if (kind == JS_ITERATOR_KIND_KEY_AND_VALUE) {
        for (uint32_t i = 0; i < width; ++i) {
            JSValue value = items[i];
            JSValueConst pair[] = {listed_names[i], value};
            items[i] = js_create_array(ctx, 2, pair);
            if (JS_IsException(items[i])) stop_run(4);
            JS_FreeValue(ctx, value);
        }
    }
    return list;
}

// Give for-in the names of a row in the order of Object.keys.
static void enumerate_row(JSContext *ctx, JSValueConst row, JSObject *iterator) {
    JSValueConst object = JS_MKPTR(JS_TAG_OBJECT, iterator);
    if (!listed_layout) {
        if (!listed_names) list_names(ctx, row);
        for (uint32_t i = 0; i < width; ++i) {
            JSAtom name = names[listed_columns[i]];
            if (JS_DefinePropertyValue(ctx, object, name, JS_NULL, JS_PROP_ENUMERABLE) < 0) stop_run(4);
        }
        listed_layout = js_dup_shape(iterator->shape);
        return;
    }
    JSProperty *props = js_malloc(ctx, sizeof *props * listed_layout->prop_size);
    for (uint32_t i = 0; i < width; ++i) props[i].u.value = JS_NULL;
    js_free(ctx, iterator->prop);
    iterator->prop = props;
    js_free_shape(ctx->rt, iterator->shape);
    iterator->shape = js_dup_shape(listed_layout);
}

static void prepare_rows(JSContext *ctx) {
    JSValue plain = JS_NewObjectProto(ctx, JS_NULL);
    if (JS_IsException(plain)) stop_run(4);
    for (uint32_t i = 0; i < width; ++i)
        if (JS_DefinePropertyValue(ctx, plain, names[i], JS_NULL, JS_PROP_ENUMERABLE) < 0) stop_run(4);
    // Every manifest atom must have one enumerable data slot, in order.
    JSShape *shape = JS_VALUE_GET_OBJ(plain)->shape;
    if (shape->prop_count != width) stop_run(8);
    JSShapeProperty *props = get_shape_prop(shape);
    for (uint32_t i = 0; i < width; ++i)
        if (props[i].atom != names[i] || props[i].flags != JS_PROP_ENUMERABLE) stop_run(8);
    row_layout = js_dup_shape(shape);
    JS_FreeValue(ctx, plain);
    blocks = width / BLOCK;
    if ((uint64_t)count * blocks >= SIZE_MAX / sizeof *marks) stop_run(4);
    marks = js_calloc(ctx, (size_t)count * blocks + 1, sizeof *marks);
    starts = js_malloc(ctx, width * sizeof *starts);
    fresh = js_malloc(ctx, width * sizeof *fresh);
    fresh_columns = js_malloc(ctx, width * sizeof *fresh_columns);
    held = js_malloc(ctx, (blocks + 1) * sizeof *held);
    keys = js_malloc(ctx, width * sizeof *keys);
    for (uint32_t i = 0; i < width; ++i) {
        fresh[i] = JS_UNINITIALIZED;
        keys[i] = JS_NULL;
    }
    for (int i = 0; i < 128; ++i) {
        char c = i;
        JSString *string = js_alloc_string(ctx, 7, 0);
        string->len = 1;
        memcpy(string + 1, &(uint16_t){c}, 2);
        single[i] = JS_MKPTR(JS_TAG_STRING, string);
        alone[i] = c != '"' && !ends[i];
    }
    spares = 65536;
    pairs = js_malloc(ctx, 65536 * sizeof *pairs);
    for (int i = 0; i < 65536; ++i) pairs[i] = JS_NULL;
}

static JSValue read_row(JSContext *ctx, JSValueConst self, int argc, JSValueConst *argv) {
    uint32_t index;
    if (!argc || JS_ToUint32(ctx, &index, argv[0]) || index >= count)
        return JS_UNDEFINED;
    if (!row_layout) prepare_rows(ctx);
    JSValue value = JS_NewObjectProtoClass(ctx, JS_NULL, row_class);
    if (JS_IsException(value)) stop_run(4);
    JSObject *row = JS_VALUE_GET_OBJ(value);
    row->u.row.index = index;
    row->u.row.listed = false;
    row->u.row.cells = NULL;
    row->extensible = false;
    return value;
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
    if (!array && id != JS_CLASS_OBJECT && id != row_class) stop_run(6);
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
        if (id != JS_CLASS_OBJECT && id != JS_CLASS_ERROR && id != row_class) break;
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
    if (JS_NewClass(rt, row_class, &row_def)) stop_run(8);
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
