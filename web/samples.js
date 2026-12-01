const verse = [
  'The wind that lifts the chaff will leave the grain,',
  'and what the wind has left the wind will lift again.',
  'The grain that falls, the grain that stays, the grain',
  'that fell before: the wind has left the same again.',
].join('\n');

const code = Array.from({ length: 14 }, (_, i) => {
  const name = ['offset', 'length', 'symbol', 'state'][i % 4];
  return `function read_${name}_${i}(stream) {\n  const ${name} = stream.bits(${3 + (i % 5)});\n  return ${name} + ${i * 8};\n}`;
}).join('\n\n');

const rows = Array.from({ length: 40 }, (_, i) =>
  JSON.stringify({ id: 1000 + i, field: ['north', 'south', 'mill'][i % 3], moisture: 11 + ((i * 7) % 30) / 10, ok: i % 5 !== 0 }),
).join('\n');

let x = 12345;
const noise = Array.from({ length: 900 }, () => {
  x = (Math.imul(x, 1664525) + 1013904223) >>> 0;
  return 'abcdefghijklmnopqrstuvwxyz0123456789'[(x >>> 16) % 36];
}).join('');

export const SAMPLES = {
  'A verse': verse,
  'Program code': code,
  'JSON rows': rows,
  'Long runs': 'a'.repeat(300) + 'b'.repeat(120) + 'ab'.repeat(90) + 'c'.repeat(40),
  'Letters with no pattern': noise,
};
