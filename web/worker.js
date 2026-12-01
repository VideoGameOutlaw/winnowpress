import { load } from './wasm.js';

const start = async () => load(await (await fetch(new URL('winnowpress.wasm', import.meta.url))).arrayBuffer());
let ready = start();

self.onmessage = async ({ data: { id, method, args } }) => {
  try {
    const value = (await ready)[method](...args);
    self.postMessage({ id, value });
  } catch (e) {
    // A trap leaves the instance unusable, so the next call gets a new one.
    if (e instanceof WebAssembly.RuntimeError) ready = start();
    self.postMessage({ id, error: e.message });
  }
};
