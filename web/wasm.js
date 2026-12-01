// Glue for the hand-rolled WebAssembly interface; see crates/wasm/src/lib.rs.
export const FORMATS = ['deflate', 'zlib', 'gzip', 'zstd', 'lz4', 'bzip2', 'xz', 'cm'];

export async function load(source) {
  const { instance } = await WebAssembly.instantiate(source, {});
  const x = instance.exports;
  const give = (bytes) => {
    const at = x.input_reserve(bytes.length);
    new Uint8Array(x.memory.buffer, at, bytes.length).set(bytes);
  };
  const take = (ptr, len) => new Uint8Array(x.memory.buffer, ptr, len).slice();
  const output = () => take(x.output_ptr(), x.output_len());
  const text = () => new TextDecoder().decode(output());
  const report = (status) => {
    if (status !== 0) throw new Error(text());
    return { anatomy: JSON.parse(text()), bytes: take(x.decoded_ptr(), x.decoded_len()) };
  };
  return {
    analyze(bytes, format, level) {
      give(bytes);
      return report(x.analyze(FORMATS.indexOf(format), level));
    },
    analyzePacked(bytes) {
      give(bytes);
      return report(x.analyze_packed());
    },
    pack(bytes, format, level) {
      give(bytes);
      if (x.pack(FORMATS.indexOf(format), level) !== 0) throw new Error('unknown format');
      return output();
    },
    compare(bytes) {
      give(bytes);
      x.compare();
      return JSON.parse(text());
    },
  };
}
