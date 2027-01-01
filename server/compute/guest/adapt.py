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
for fn, code in [("JS_ThrowOutOfMemory", 4), ("JS_ThrowStackOverflow", 5)]:
    anchor = f"JSValue {fn}(JSContext *ctx)\n{{"
    replace(anchor, anchor + f"\n    stop_run({code});")
Path("quickjs.c").write_text(src)
Path("rows.h").write_text("static const char bootstrap[] = {" +
                          ",".join(map(str, Path("rows.js").read_bytes())) + ",0};")
