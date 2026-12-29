// The demo checks that run directly on the engine, without a browser.
export const wasm = process.argv[2] ?? "target/wasm32-unknown-unknown/wasm/chronograph_wasm.wasm";

export function checks(name) {
  let passed = 0;
  return {
    async check(label, fn) {
      await fn();
      passed += 1;
      console.log(`ok - ${name}: ${label}`);
    },
    count: () => passed,
  };
}
