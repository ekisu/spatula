import os from 'node:os';
import path from 'node:path';
import { promises as fs } from 'node:fs';
import { DatabaseSync } from 'node:sqlite';
import crypto from 'node:crypto';

const BASE_DIR = process.env.TEMP_MCP_DIR || path.join(os.tmpdir(), 'opencode');
const OPENCODE_DB = process.env.OPENCODE_DB || path.join(os.homedir(), '.local/share/opencode/opencode-stable.db');

const MIME_EXT = {
  'image/png': 'png',
  'image/jpeg': 'jpg',
  'image/gif': 'gif',
  'image/webp': 'webp',
  'image/svg+xml': 'svg',
};

const TOOLS = [
  {
    name: 'save_temp',
    description:
      'Write text or base64 data to a temp file under the temp base dir and return its absolute path. ' +
      'Useful for persisting tool-result bytes/strings (e.g. an SVG or PNG produced by another MCP) to disk ' +
      'so downstream local tools can read them. The file is written inside the base dir; filename and subdir ' +
      'are sanitized (no path traversal).',
    inputSchema: {
      type: 'object',
      properties: {
        data: { type: 'string', description: 'Content to write.' },
        encoding: {
          type: 'string',
          enum: ['utf8', 'base64'],
          default: 'utf8',
          description: 'Interpretation of `data`: utf8 text, or base64 (decoded to binary).',
        },
        filename: {
          type: 'string',
          description: 'File name for the write. Must be a plain name (no path separators). Defaults to a generated name.',
        },
        subdir: {
          type: 'string',
          description: 'Optional single subdirectory under the base dir to write into (created if missing).',
        },
      },
      required: ['data'],
    },
  },
  {
    name: 'read_temp',
    description:
      'Read a file inside the temp base dir. Returns the content as utf8 text or base64, plus the byte count.',
    inputSchema: {
      type: 'object',
      properties: {
        path: {
          type: 'string',
          description: 'Path to the file, absolute or relative to the base dir (must stay inside the base dir).',
        },
        encoding: {
          type: 'string',
          enum: ['utf8', 'base64'],
          default: 'utf8',
        },
      },
      required: ['path'],
    },
  },
  {
    name: 'list_temp',
    description: 'List files inside the temp base dir (optionally within one subdirectory).',
    inputSchema: {
      type: 'object',
      properties: {
        subdir: { type: 'string', description: 'Optional single subdirectory to list.' },
      },
    },
  },
  {
    name: 'extract_latest_attachment',
    description:
      'Find the most recent image attachment stored in the opencode session database and write it to a file ' +
      'under the temp base dir, returning the absolute path. Tool calls that produce images (e.g. the Penpot ' +
      'MCP export_shape, or egui screenshots) persist them as base64 data URLs in the tool part attachment ' +
      'state, so this recovers the image produced by a previous call after the call has settled. ' +
      'The scan is ordered by part creation time, newest first.',
    inputSchema: {
      type: 'object',
      properties: {
        mimePrefix: {
          type: 'string',
          default: 'image/',
          description: 'Only consider attachments whose mime starts with this. Default "image/".',
        },
        filename: {
          type: 'string',
          description: 'Optional output file name (plain name). Defaults to attachment-<timestamp>.<ext>.',
        },
        sessionId: {
          type: 'string',
          description: 'Optional session id filter (exact match) to narrow the scan to one session.',
        },
        dbPath: {
          type: 'string',
          description: 'Path to the opencode database. Defaults to the OPENCODE_DB env var or the stable session DB.',
        },
      },
    },
  },
];

function sanitizeSegment(segment, label) {
  if (typeof segment !== 'string' || segment.length === 0) return null;
  if (segment === '.' || segment === '..') throw new Error(`${label} must not be '.' or '..'`);
  if (segment.includes('/') || segment.includes('\\') || segment.includes('\0')) {
    throw new Error(`${label} must be a plain name without path separators`);
  }
  return segment;
}

function resolveTarget(filename, subdir) {
  const name = sanitizeSegment(filename, 'filename') || `export-${Date.now()}-${crypto.randomBytes(4).toString('hex')}.bin`;
  let target = path.join(BASE_DIR, name);
  if (subdir) {
    const dir = sanitizeSegment(subdir, 'subdir');
    target = path.join(BASE_DIR, dir, name);
  }
  const rel = path.relative(BASE_DIR, target);
  if (rel.startsWith('..') || path.isAbsolute(rel)) throw new Error('resolved path escapes the base dir');
  return target;
}

function resolveRead(requestedPath) {
  let target = requestedPath;
  if (!path.isAbsolute(target)) target = path.join(BASE_DIR, target);
  const rel = path.relative(BASE_DIR, target);
  if (rel.startsWith('..') || path.isAbsolute(rel)) throw new Error('path escapes the base dir');
  return target;
}

async function extractAttachment(args = {}) {
  const mimePrefix = args.mimePrefix || 'image/';
  const dbPath = args.dbPath || OPENCODE_DB;

  let db;
  try {
    db = new DatabaseSync(dbPath, { readOnly: true });
  } catch (err) {
    throw new Error(`could not open opencode database ${dbPath}: ${err.message}`);
  }
  try {
    const where = args.sessionId ? 'session_id = ? AND' : '';
    const params = args.sessionId ? [args.sessionId] : [];
    const rows = db
      .prepare(
        `select id, session_id, data from part
         where ${where} data like '%data:image%'
         order by time_created desc limit 50`,
      )
      .all(...params);

    for (const row of rows) {
      let parsed;
      try {
        parsed = JSON.parse(row.data);
      } catch {
        continue;
      }
      const state = parsed?.state;
      const attachments = Array.isArray(state?.attachments) ? state.attachments : [];
      const match = attachments.find((a) => typeof a?.url === 'string' && a.mime?.startsWith(mimePrefix) && a.url.startsWith('data:'));
      if (!match) continue;

      const commaIndex = match.url.indexOf(',');
      if (commaIndex === -1) continue;
      const buf = Buffer.from(match.url.slice(commaIndex + 1), 'base64');
      const ext = MIME_EXT[match.mime] || 'bin';
      const name = sanitizeSegment(args.filename, 'filename') || `attachment-${Date.now()}.${ext}`;
      const target = path.join(BASE_DIR, name);
      await fs.writeFile(target, buf);
      return {
        path: target,
        bytes: buf.length,
        mime: match.mime,
        partId: row.id,
        sessionId: row.session_id,
      };
    }
    throw new Error(`no image attachment found (mimePrefix "${mimePrefix}") in ${dbPath}`);
  } finally {
    db.close();
  }
}

async function handleCall(name, args) {
  args = args || {};
  switch (name) {
    case 'save_temp': {
      if (typeof args.data !== 'string') throw new Error('`data` is required');
      const encoding = args.encoding === 'base64' ? 'base64' : 'utf8';
      const target = resolveTarget(args.filename, args.subdir);
      await fs.mkdir(path.dirname(target), { recursive: true });
      const buf = encoding === 'base64' ? Buffer.from(args.data, 'base64') : Buffer.from(args.data, 'utf8');
      await fs.writeFile(target, buf);
      return { path: target, bytes: buf.length, encoding };
    }
    case 'read_temp': {
      if (typeof args.path !== 'string') throw new Error('`path` is required');
      const target = resolveRead(args.path);
      const buf = await fs.readFile(target);
      const encoding = args.encoding === 'base64' ? 'base64' : 'utf8';
      return {
        path: target,
        bytes: buf.length,
        data: encoding === 'base64' ? buf.toString('base64') : buf.toString('utf8'),
      };
    }
    case 'list_temp': {
      let dir = BASE_DIR;
      if (args.subdir) dir = path.join(BASE_DIR, sanitizeSegment(args.subdir, 'subdir'));
      let entries;
      try {
        entries = await fs.readdir(dir, { withFileTypes: true });
      } catch {
        entries = [];
      }
      const files = [];
      for (const e of entries) {
        if (!e.isFile()) continue;
        const p = path.join(dir, e.name);
        const st = await fs.stat(p);
        files.push({ name: e.name, path: p, bytes: st.size });
      }
      files.sort((a, b) => b.bytes - a.bytes);
      return { files };
    }
    case 'extract_latest_attachment':
      return extractAttachment(args);
    default:
      throw new Error(`unknown tool: ${name}`);
  }
}

function send(msg) {
  process.stdout.write(JSON.stringify(msg) + '\n');
}

let buffer = '';
process.stdin.setEncoding('utf8');
process.stdin.on('data', (chunk) => {
  buffer += chunk;
  let idx;
  while ((idx = buffer.indexOf('\n')) >= 0) {
    const line = buffer.slice(0, idx).trim();
    buffer = buffer.slice(idx + 1);
    if (!line) continue;
    let msg;
    try {
      msg = JSON.parse(line);
    } catch (err) {
      continue;
    }
    if (msg.id === undefined || msg.id === null) continue;

    queue = queue.then(() => handle(msg));
  }
});

let queue = Promise.resolve();

function handle(msg) {
  const respond = (result) => send({ jsonrpc: '2.0', id: msg.id, result });
  const respondError = (code, message) => send({ jsonrpc: '2.0', id: msg.id, error: { code, message } });

  try {
    switch (msg.method) {
      case 'initialize':
        respond({
          protocolVersion: msg.params?.protocolVersion || '2024-11-05',
          capabilities: { tools: { listChanged: false } },
          serverInfo: { name: 'tempfile', version: '0.1.0' },
        });
        return Promise.resolve();
      case 'tools/list':
        respond({ tools: TOOLS });
        return Promise.resolve();
      case 'tools/call':
        return handleCall(msg.params?.name, msg.params?.arguments)
          .then((result) =>
            respond({
              content: [{ type: 'text', text: JSON.stringify(result) }],
              structuredContent: result,
              isError: false,
            }),
          )
          .catch((err) => respondError(-32603, err instanceof Error ? err.message : String(err)));
      case 'ping':
        respond({});
        return Promise.resolve();
      default:
        respondError(-32601, `method not found: ${msg.method}`);
        return Promise.resolve();
    }
  } catch (err) {
    respondError(-32603, err instanceof Error ? err.message : String(err));
    return Promise.resolve();
  }
}
