import type { MeetingTurn } from "@/bindings";

// The feed is sorted by start time. The latest end through each position
// lets a backward scan stop safely even when a long turn encloses short ones.
export function indexTurns(turns: Pick<MeetingTurn, "start_ms" | "end_ms">[]) {
  let latest = 0;
  const latestEnds = turns.map(
    ({ end_ms }) => (latest = Math.max(latest, end_ms)),
  );
  return (position: number) => {
    let low = 0;
    let high = turns.length;
    while (low < high) {
      const mid = (low + high) >>> 1;
      if (turns[mid].start_ms <= position) low = mid + 1;
      else high = mid;
    }

    const active = new Set<number>();
    for (let i = low - 1; i >= 0 && latestEnds[i] > position; i--) {
      if (turns[i].end_ms > position) active.add(i);
    }
    return active;
  };
}
