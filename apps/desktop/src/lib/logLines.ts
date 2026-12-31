// Which lines a log view shows. No imports, so scripts/log-lines.test.mjs can run it directly.

interface Line {
  task?: boolean;
  new_run?: boolean;
}

/** The first line of the last run in `lines`, or of the last task. -1 when none begins there. */
const lastStart = (lines: Line[], task: boolean) => lines.reduce((at, l, i) => (l.new_run && !!l.task === task ? i : at), -1);

/** `shown` with the lines that just arrived. A run shows alone: the output of the run before
 * its first line goes. The same for a task, and neither touches the other. */
export function addLines<L extends Line>(shown: L[], added: L[]): L[] {
  const app = lastStart(added, false);
  const task = lastStart(added, true);
  if (app < 0 && task < 0) return shown.concat(added);
  return [
    ...shown.filter((l) => (l.task ? task : app) < 0),
    ...added.filter((l, i) => i >= (l.task ? task : app)),
  ];
}

/** The current run: the app's lines, and those of tasks that ran since it began. */
export function currentRun<L extends Line>(lines: L[]): L[] {
  const start = lastStart(lines, false);
  return start <= 0 ? lines : lines.filter((l, i) => !l.task || i >= start);
}
