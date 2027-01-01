# SPDX-License-Identifier: Apache-2.0
"""Small, checked changes to the pinned interpreter. Fail on source drift."""
from pathlib import Path

src = Path("quickjs.c").read_text()


def replace(old, new):
    global src
    if src.count(old) != 1:
        raise ValueError(old)
    src = src.replace(old, new)


# Parse the outer arrow directly. No wrapper, preliminary execution or string
# matching on the program. Leave nested ordinary functions to the JS parser.
anchor = "    if (js_parse_directives(s))\n        return -1;\n\n    fd->is_global_var"
replace(anchor, """    if (program_mode) {
        if (!((s->token.val == '(' &&
               js_parse_skip_parens_token(s, NULL, true) == TOK_ARROW) ||
              (s->token.val == TOK_IDENT && peek_token(s, true) == TOK_ARROW)))
            return js_parse_error(s, "expected one arrow function");
        if (js_parse_function_decl(s, JS_PARSE_FUNC_ARROW, JS_FUNC_NORMAL,
                                   JS_ATOM_NULL, s->token.ptr,
                                   s->token.line_num, s->token.col_num))
            return -1;
        if (s->token.val == ';' && next_token(s))
            return -1;
        if (s->token.val != TOK_EOF)
            return js_parse_error(s, "unexpected text after arrow function");
        emit_return(s, true);
        return 0;
    }
""" + anchor)
anchor = "    /* generator function: yield after the parameters are evaluated */"
replace(anchor, """    if (program_mode && (func_kind != JS_FUNC_NORMAL ||
        (!fd->parent->parent && (fd->arg_count != 1 || !fd->has_simple_parameter_list)))) {
        js_parse_error(s, "expected one parameter and synchronous functions");
        goto fail;
    }
""" + anchor)
anchor = "    case TOK_IMPORT:\n        import_line_num = s->token.line_num;"
replace(anchor, """    case TOK_IMPORT:
        if (program_mode)
            return js_parse_error(s, "import is unavailable");
        import_line_num = s->token.line_num;""")
anchor = "            if (token_is_pseudo_keyword(s, JS_ATOM_async) &&\n                peek_token(s, true) != '\\n') {"
replace(anchor, """            if (program_mode && s->token.u.ident.atom == JS_ATOM_await)
                return js_parse_error(s, "await is unavailable");
""" + anchor)
# Preserve real source coordinates without parsing a user-editable stack.
anchor = "    build_backtrace(ctx, ctx->rt->current_exception, JS_UNDEFINED, s->filename,"
replace(anchor, """    if (program_mode)
        location(s->token.line_num, err_col_num);
""" + anchor)
anchor = " exception:\n    if (needs_backtrace(rt->current_exception)"
replace(anchor, """ exception:
    if (program_mode && b->filename == program_atom && !reply.line) {
        int column;
        int line = find_line_num(ctx, b, pc - b->byte_code_buf - 1, &column);
        location(line, column);
    }
    if (needs_backtrace(rt->current_exception)""")
anchor = "    rt->current_exception = obj;\n    return JS_EXCEPTION;"
replace(anchor, """    if (program_mode && !rt->in_build_stack_trace)
        reply.line = reply.column = 0;
""" + anchor)
# Rows are objects of a class in guest.c. They keep no cells in the property
# table. Names and flags come from the layout of the plain object.
anchor = "        JSValue object_data;    /* for JS_SetObjectData(): 8/16/16 bytes */"
replace(anchor, anchor + """
        struct { uint32_t index; bool listed; struct row_cells *cells; } row; /* row_class */""")
for anchor in ("    tab_exotic = NULL;\n    sh = p->shape;",
               "    num_sorted = true;\n    sh = p->shape;"):
    replace(anchor, anchor[:-len("p->shape;")] + "p->class_id == row_class ? row_layout : p->shape;")
anchor = "                if (flags_only) {\n                    // not worth optimizing"
replace(anchor, """                if (flags_only && p->class_id == row_class) {
                    *pflags = JS_PROP_ENUMERABLE;
                    return em->get_own_property(ctx, NULL, JS_MKPTR(JS_TAG_OBJECT, p), prop);
                }
""" + anchor)
# The same results on shorter ways, for programs that read many cells.
# r.name on a row.
anchor = "                    p = JS_VALUE_GET_OBJ(obj);\n                    for(;;) {\n                        prs = find_own_property(&pr, p, atom);\n                        if (prs) {\n                            /* found */\n                            if (unlikely(prs->flags & JS_PROP_TMASK))\n                                goto get_field_slow_path;"
replace(anchor, anchor.replace("\n", """
                    if (p->class_id == row_class) {
                        val = row_get(ctx, obj, atom, obj);
                        JS_FreeValue(ctx, obj);
                        sp[-1] = val;
                        BREAK;
                    }
""", 1))
# r[key] on a row, also directly from two local variables, and n++.
anchor = "                sp[0] = js_dup(var_buf[idx]);\n                sp++;\n            }\n            BREAK;\n        CASE(OP_put_loc_check):"
replace(anchor, """                if (pc[0] == OP_get_loc_check && pc[3] == OP_get_array_el) {
                    JSValue row = var_buf[idx], key = var_buf[get_u16(pc + 1)];
                    if (JS_VALUE_GET_TAG(row) == JS_TAG_OBJECT &&
                        JS_VALUE_GET_TAG(key) == JS_TAG_STRING &&
                        JS_VALUE_GET_OBJ(row)->class_id == row_class) {
                        *sp++ = read_key(ctx, row, key);
                        pc += 4;
                        BREAK;
                    }
                }
                if (pc[0] == OP_post_inc && pc[1] == OP_put_loc_check &&
                    get_u16(pc + 2) == idx && pc[4] == OP_drop &&
                    JS_VALUE_GET_TAG(var_buf[idx]) == JS_TAG_INT &&
                    JS_VALUE_GET_INT(var_buf[idx]) != INT32_MAX) {
                    var_buf[idx] = js_int32(JS_VALUE_GET_INT(var_buf[idx]) + 1);
                    pc += 5;
                    BREAK;
                }
""" + anchor)
anchor = "                sf->cur_pc = pc;\n                val = JS_GetPropertyValue(ctx, sp[-2], sp[-1]);\n                JS_FreeValue(ctx, sp[-2]);"
replace(anchor, """                if (JS_VALUE_GET_TAG(sp[-2]) == JS_TAG_OBJECT &&
                    JS_VALUE_GET_TAG(sp[-1]) == JS_TAG_STRING &&
                    JS_VALUE_GET_OBJ(sp[-2])->class_id == row_class) {
                    val = read_key(ctx, sp[-2], sp[-1]);
                    JS_FreeValue(ctx, sp[-1]);
                    JS_FreeValue(ctx, sp[-2]);
                    sp[-2] = val;
                    sp--;
                    BREAK;
                }
""" + anchor)
# A test for null or a type is mostly followed by a jump. Take it directly.
anchor = "        set_true:\n            sp[-1] = JS_TRUE;\n            BREAK;\n        free_and_set_false:\n            JS_FreeValue(ctx, sp[-1]);\n"


def jump(taken, passed):
    return f"""            if (pc[0] == {taken}) {{
                sp--;
                pc += 1 + (int8_t)pc[1];
                BREAK;
            }}
            if (pc[0] == {passed}) {{
                sp--;
                pc += 2;
                BREAK;
            }}
"""


replace(anchor, anchor.replace("set_true:\n", "set_true:\n" + jump("OP_if_true8", "OP_if_false8")) +
        jump("OP_if_false8", "OP_if_true8"))
# Most strings of cells live for one row. Keep the room of short ones.
anchor = "            js_free_rt(rt, strv(str));\n            break;\n        }\n        js_free_rt(rt, str);"
replace(anchor, anchor[:anchor.index("        }\n")] + """        case JS_STRING_KIND_NORMAL:
            if (keep_string(str))
                return;
            break;
        }
        js_free_rt(rt, str);""")
# Object.keys, Object.values and Object.entries of a row.
anchor = "    if (JS_GetOwnPropertyNamesInternal(ctx, &atoms, &len, p, flags & ~JS_GPN_ENUM_ONLY))"
replace(anchor, """    if (p->class_id == row_class && (flags & JS_GPN_STRING_MASK)) {
        r = list_row(ctx, obj, kind);
        JS_FreeValue(ctx, obj);
        return r;
    }
""" + anchor)
# for-in over a row.
anchor = "    normal_case:\n"
replace(anchor, anchor + """        if (p->class_id == row_class) {
            enumerate_row(ctx, obj, JS_VALUE_GET_OBJ(enum_obj));
            return enum_obj;
        }
""")
anchor = "            if (p->class_id == JS_CLASS_PROXY)\n                break;\n        }\n        ret = JS_HasProperty(ctx, obj, prop);"
replace(anchor, "            if (p->class_id == row_class)\n                break;\n" + anchor)
# for-of over an ordinary array with its own iterator. The condition that the
# compiler puts after this instruction is known, so take its jump as well.
struct = """typedef struct JSArrayIteratorData {
    JSValue obj;
    JSIteratorKindEnum kind;
    uint32_t idx;
} JSArrayIteratorData;
"""
replace(struct, "")
anchor = "static __exception int js_for_of_next("
replace(anchor, struct + """
static JSValue js_array_iterator_next(JSContext *ctx, JSValueConst this_val,
                                      int argc, JSValueConst *argv,
                                      int *pdone, int magic);

static inline JSValue *next_element(JSValueConst iterator, JSValueConst next)
{
    if (!JS_IsObject(iterator) || !JS_IsObject(next))
        return NULL;
    JSObject *p = JS_VALUE_GET_OBJ(iterator), *f = JS_VALUE_GET_OBJ(next);
    if (p->class_id != JS_CLASS_ARRAY_ITERATOR || f->class_id != JS_CLASS_C_FUNCTION ||
        f->u.cfunc.c_function.iterator_next != js_array_iterator_next)
        return NULL;
    JSArrayIteratorData *it = p->u.array_iterator_data;
    if (it->kind != JS_ITERATOR_KIND_VALUE || !JS_IsObject(it->obj))
        return NULL;
    p = JS_VALUE_GET_OBJ(it->obj);
    /* The count is 0 if the values are not in an array of their own. */
    if (p->class_id != JS_CLASS_ARRAY || it->idx >= p->u.array.count)
        return NULL;
    return &p->u.array.u.values[it->idx++];
}

""" + anchor)
anchor = "                int offset = -3 - pc[0];\n                pc += 1;\n                sf->cur_pc = pc;\n                if (js_for_of_next("
replace(anchor, """                JSValue *record = sp - 3 - pc[0];
                JSValue *element = next_element(record[0], record[1]);
                if (element) {
                    *sp++ = js_dup(*element);
                    if (pc[1] == OP_if_false8) {
                        pc += 2;
                        pc += (int8_t)pc[0];
                    } else {
                        *sp++ = JS_FALSE;
                        pc += 1;
                    }
                    BREAK;
                }
""" + anchor)
for fn, code in [("JS_ThrowOutOfMemory", 4), ("JS_ThrowStackOverflow", 5)]:
    anchor = f"JSValue {fn}(JSContext *ctx)\n{{"
    replace(anchor, anchor + f"\n    stop_run({code});")
Path("quickjs.c").write_text(src)
Path("rows.h").write_text("static const char bootstrap[] = {" +
                          ",".join(map(str, Path("rows.js").read_bytes())) + ",0};")
