// SPDX-License-Identifier: Apache-2.0
rows => {
  const seen = new Set();
  const queue = [globalThis, rows, rows.at(0), () => {}, function () {}, class Example {},
    rows[Symbol.iterator](), [][Symbol.iterator](), new Map().entries(), new Set().keys(),
    'a'.matchAll(/a/g), ''[Symbol.iterator](), (function () { return arguments })(),
    [].values().map(x => x), new Error()];
  const forbidden = /^(Function|GeneratorFunction|AsyncFunction|AsyncGeneratorFunction|eval|Date|now|random|Promise|setTimeout|setInterval|queueMicrotask|WeakRef|FinalizationRegistry|SharedArrayBuffer|Atomics|localeCompare|toLocale.*)$/;
  while (queue.length) {
    const x = queue.pop();
    if (x === null || (typeof x !== "object" && typeof x !== "function") || seen.has(x)) continue;
    seen.add(x);
    if (typeof x === "function" && forbidden.test(x.name)) return false;
    queue.push(Object.getPrototypeOf(x));
    for (const k of Reflect.ownKeys(x)) {
      const d = Object.getOwnPropertyDescriptor(x, k);
      queue.push(d.value, d.get, d.set);
    }
  }
  return seen.size > 450;
}
