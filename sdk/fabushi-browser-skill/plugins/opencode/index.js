import { readFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";

const skillsPath = fileURLToPath(new URL("./skills", import.meta.url));
const skillFile = fileURLToPath(
  new URL("./skills/fabushi-browser/SKILL.md", import.meta.url)
);

/**
 * Dual OpenCode 1 (`server()`) & OpenCode 2 (`setup()`) adapter for `fabushi-browser`.
 */
export default {
  id: "fabushi.browser",
  async server() {
    return {
      config: async (config) => {
        config.skills ??= {};
        config.skills.paths ??= [];
        if (!config.skills.paths.includes(skillsPath)) {
          config.skills.paths.push(skillsPath);
        }
      },
    };
  },
  async setup(ctx) {
    const markdown = await readFile(skillFile, "utf8");
    const match = markdown.match(/^---\r?\n([\s\S]*?)\r?\n---\r?\n?([\s\S]*)$/);
    if (!match) {
      throw new Error(`Invalid Skill frontmatter in ${skillFile}`);
    }
    const [, frontMatter, content] = match;
    const field = (key) => {
      const hit = frontMatter.match(new RegExp(`^${key}:\\s*(.+)$`, "m"));
      if (!hit) throw new Error(`Skill frontmatter missing '${key}'`);
      return hit[1].trim().replace(/^["']|["']$/g, "");
    };
    const skill = {
      id: "fabushi-browser",
      name: field("name"),
      description: field("description"),
      path: skillFile,
      content,
    };
    await ctx.skill.transform((editor) => {
      if (!editor.get(skill.id)) {
        editor.add(skill);
      }
    });
  },
};
