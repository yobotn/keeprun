// One prompt for a coding agent with everything the Overview warns about, not only the errors
// in the output. Put together here, so it also works with an older agent on another computer.
import type { AppView, IssueReport, Notice } from "./api";

const one = (s: string) => s.replace(/\s*\n\s*/g, " ").trim();

/** What is wrong, one item each, apart from the printed errors and the port: the agent writes those. */
function problems(app: AppView, notices: Notice[]): string[] {
  const out: string[] = [];
  if (app.failure) out.push(`It could not start: ${one(app.failure)}`);
  else if (app.state === "failed") out.push("It crashed several times in a row, so Keeprun stopped restarting it.");
  const m = app.migration;
  if (m) {
    const parts = ["The database looks older than the code."];
    if (m.error) parts.push(`The app printed: ${one(m.error)}`);
    if (m.new_files.length) parts.push(`Migration files added since the last migrate run: ${m.new_files.join(", ")}.`);
    parts.push(
      m.task
        ? `The saved task "${m.task}" migrates it.`
        : 'The app has no migrate task in Keeprun. Find out how this project brings its database up to date. If it should do that by itself, find out why it did not. Otherwise add a "migrate" task to keeprun.json.',
    );
    out.push(parts.join(" "));
  }
  if (app.build?.stale)
    out.push(
      app.build.built_commit
        ? `The build is behind the code: built from ${app.build.built_commit.slice(0, 7)}, checked out ${app.build.commit.slice(0, 7)}. The task "${app.build.task}" builds it.`
        : `The app is not built yet. The task "${app.build.task}" builds it.`,
    );
  for (const n of notices) out.push(one(n.text) + (n.fix ? ` \`${n.fix}\`` : ""));
  if (app.restart_needed) out.push("The folder, command or environment changed since the app started. A restart applies it.");
  const env = app.env_file ? app.env_file_status : null;
  if (env?.error) out.push(`The env file ${app.env_file} was not loaded: ${one(env.error)}`);
  else if (env?.changed.length) out.push(`${app.env_file} changed since the app started (${env.changed.join(", ")}). A restart applies it.`);
  if (app.state === "running" && app.health && !app.health.ok) out.push(`The health check fails, ${app.health.failures} times in a row: ${one(app.health.detail)}`);
  if (app.outside?.length)
    out.push(`The app also runs outside Keeprun: ${app.outside.map((c) => `${c.name} (PID ${c.pid}${c.ports.length ? `, port ${c.ports.join(", ")}` : ""})`).join("; ")}. Only the copy in Keeprun should run.`);
  return out;
}

/** Whether the Overview warns about anything a prompt can be made of. */
export const hasProblems = (app: AppView, notices: Notice[]) => !!app.issue || (app.state === "running" && !!app.port_mismatch) || problems(app, notices).length > 0;

/** Null when there is nothing to fix. `notices`: the ones the user did not dismiss. */
export function fixPrompt(app: AppView, report: IssueReport, notices: Notice[]): string | null {
  const list = problems(app, notices).map((p) => `- ${p}`).join("\n");
  const parts: string[] = [];
  if (report.prompt) parts.push(report.prompt.trim());
  if (app.port_mismatch && report.port_prompt) parts.push(report.port_prompt.trim());
  if (list) {
    if (parts.length) parts.push(`Keeprun also warns about this app. These can have the same cause as the errors:\n${list}`);
    else
      parts.push(
        `My app "${app.name}" runs in Keeprun, which keeps it running in the background on Windows. Keeprun warns about this:\n${list}\n\n` +
          `Folder: ${app.cwd}\nCommand: ${app.command}\nState: ${app.state}\n\n` +
          `\`keeprun status ${app.id}\` shows the state and \`keeprun logs ${app.id} -n 100\` the latest output.`,
      );
    parts.push(
      "Find the cause of each one and fix what belongs in the project. If a fix needs a `keeprun` command that changes the app's settings or its database, show me the command and ask before you run it.",
    );
  }
  return parts.length ? parts.join("\n\n") + "\n" : null;
}
