// SPDX-License-Identifier: Apache-2.0
// Evaluated in a fresh realm before parsing the submitted function.
((read, length) => {
    "use strict";
    const freeze = Object.freeze, trunc = Math.trunc;
    const append = Function.prototype.call.bind(Array.prototype.push);
    delete Function.prototype.constructor;
    delete globalThis.Function;
    delete globalThis.eval;
    delete globalThis.queueMicrotask;
    delete globalThis.SharedArrayBuffer;
    delete globalThis.Atomics;
    delete Math.random;
    for (const p of [Object.prototype, Array.prototype, Number.prototype,
                     BigInt.prototype, String.prototype, Object.getPrototypeOf(Uint8Array.prototype)]) {
        for (const key of Object.getOwnPropertyNames(p))
            if (key.startsWith("toLocale") || key === "localeCompare") delete p[key];
    }
    // Do not expose interpreter frames or a callback for formatting errors.
    delete Error.prepareStackTrace;
    delete Error.captureStackTrace;
    Error.stackTraceLimit = 0;
    freeze(Error);
    const check = fn => {
        if (typeof fn !== "function") throw "Expected a callback";
    };
    return freeze({
        __proto__: null,
        length,
        at(index) {
            let i = trunc(index) || 0;
            if (i < 0) i += length;
            if (i >= 0 && i < length) return read(i);
        },
        [Symbol.iterator]() {
            let i = 0;
            return {
                __proto__: null,
                next() {
                    if (i === length) return {__proto__: null, done: true};
                    return {__proto__: null, done: false, value: read(i++)};
                },
                [Symbol.iterator]() { return this; }
            };
        },
        filter(test) {
            check(test);
            const result = [];
            for (let i = 0; i < length; ++i) {
                const r = read(i);
                if (test(r, i)) append(result, r);
            }
            return result;
        },
        map(fn) {
            check(fn);
            const result = [];
            for (let i = 0; i < length; ++i) append(result, fn(read(i), i));
            return result;
        },
        reduce(fn, initial) {
            check(fn);
            if (arguments.length < 2) throw "Expected an initial value";
            for (let i = 0; i < length; ++i) initial = fn(initial, read(i), i);
            return initial;
        },
        forEach(fn) {
            check(fn);
            for (let i = 0; i < length; ++i) fn(read(i), i);
        },
        some(test) {
            check(test);
            for (let i = 0; i < length; ++i) if (test(read(i), i)) return true;
            return false;
        },
        every(test) {
            check(test);
            for (let i = 0; i < length; ++i) if (!test(read(i), i)) return false;
            return true;
        },
        find(test) {
            check(test);
            for (let i = 0; i < length; ++i) {
                const r = read(i);
                if (test(r, i)) return r;
            }
        }
    });
})
