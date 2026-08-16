import { lstat, readFile } from "node:fs/promises";
import { dirname, join, resolve } from "node:path";

const FILENAME = "AGENTS.local.md";
const MAX_BYTES = 256 * 1024;

async function exists(path) {
  try {
    await lstat(path);
    return true;
  } catch {
    return false;
  }
}

async function projectRoot(directory) {
  let current = resolve(directory);

  while (true) {
    if (await exists(join(current, ".git"))) return current;

    const parent = dirname(current);
    if (parent === current) return resolve(directory);
    current = parent;
  }
}

async function readLocalInstructions(directory) {
  const root = await projectRoot(directory);
  const candidates = [];
  let current = resolve(directory);

  while (true) {
    candidates.push(join(current, FILENAME));
    if (current === root) break;

    const parent = dirname(current);
    if (parent === current) break;
    current = parent;
  }

  const loaded = [];
  for (const path of candidates) {
    try {
      const stat = await lstat(path);
      if (!stat.isFile() || stat.size > MAX_BYTES) continue;

      const content = await readFile(path, "utf8");
      if (content.trim()) loaded.push({ path, content });
    } catch (error) {
      if (error?.code !== "ENOENT") {
        console.warn(`[opencode.local-instructions] skipped ${path}: ${error?.message ?? error}`);
      }
    }
  }

  return loaded;
}

export default {
  id: "opencode.local-instructions",
  setup: async (ctx) => {
    const directories = new Map();

    await ctx.session.hook("context", async (event) => {
      try {
        let directory = directories.get(event.sessionID);
        if (!directory) {
          const session = await ctx.session.get({ sessionID: event.sessionID });
          directory = session.location.directory;
          directories.set(event.sessionID, directory);
        }

        const files = await readLocalInstructions(directory);
        if (!files.length) return;

        event.system.push({
          type: "text",
          text: files
            .map(({ path, content }) => `Instructions from local file: ${path}\n${content}`)
            .join("\n\n"),
        });
      } catch (error) {
        console.warn(`[opencode.local-instructions] injection skipped: ${error?.message ?? error}`);
      }
    });
  },
};
