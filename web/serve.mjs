// Static server for tests, serving the page under /winnowpress/ as Pages does.
import { createServer } from 'node:http';
import { readFile } from 'node:fs/promises';
import { extname, join, normalize } from 'node:path';

const types = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.svg': 'image/svg+xml', '.wasm': 'application/wasm' };
createServer(async (req, res) => {
  const path = new URL(req.url, 'http://x').pathname;
  if (!path.startsWith('/winnowpress/')) {
    res.writeHead(404).end();
    return;
  }
  const rel = normalize(path.slice('/winnowpress/'.length)) || '.';
  const file = join(import.meta.dirname, rel === '.' ? 'index.html' : rel);
  if (!file.startsWith(import.meta.dirname)) {
    res.writeHead(404).end();
    return;
  }
  try {
    const body = await readFile(file);
    res.writeHead(200, { 'content-type': types[extname(file)] ?? 'application/octet-stream' }).end(body);
  } catch {
    res.writeHead(404).end();
  }
}).listen(Number(process.env.PORT ?? 4319), '127.0.0.1');
