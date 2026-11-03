// Formatting shared by every surface. Dates are always Portuguese, lowercase
// and without dots ("seg 12 out"), like the reference shell.

const weekdays = ["dom", "seg", "ter", "qua", "qui", "sex", "sáb"];
const months = ["jan", "fev", "mar", "abr", "mai", "jun", "jul", "ago", "set", "out", "nov", "dez"];
const monthNames = [
  "janeiro", "fevereiro", "março", "abril", "maio", "junho",
  "julho", "agosto", "setembro", "outubro", "novembro", "dezembro",
];

const pad = (n: number) => String(n).padStart(2, "0");

/** "21:39" */
export const hm = (d: Date) => `${pad(d.getHours())}:${pad(d.getMinutes())}`;
/** "21:39:05" */
export const hms = (d: Date) => `${hm(d)}:${pad(d.getSeconds())}`;
/** "seg 12 out" */
export const shortDate = (d: Date) => `${weekdays[d.getDay()]} ${pad(d.getDate())} ${months[d.getMonth()]}`;
/** "outubro de 2026" */
export const monthTitle = (d: Date) => `${monthNames[d.getMonth()]} de ${d.getFullYear()}`;
export const weekdayInitials = ["d", "s", "t", "q", "q", "s", "s"];

/** "4h12" from seconds; "" when unknown. */
export function duration(seconds: number): string {
  if (!seconds || seconds <= 0) return "";
  const minutes = Math.round(seconds / 60);
  return `${Math.floor(minutes / 60)}h${pad(minutes % 60)}`;
}

/** Green below 50 %, orange below 85 %, red above. */
export function usageColor(percent: number): string {
  if (percent >= 85) return "$red";
  if (percent >= 50) return "$orange";
  return "$green";
}

/** "1,2 GiB" */
export const gib = (v: number) => `${v.toFixed(1).replace(".", ",")} GiB`;

// What draws as nothing, or turns the text around it: the same set as the broker's
// (`hidden` in project.rs), so a name reads here as it does in a prompt.
const HIDDEN =
  /[\p{Cc}\u{ad}\u{34f}\u{61c}\u{115f}\u{1160}\u{17b4}\u{17b5}\u{180b}-\u{180f}\u{200b}-\u{200f}\u{2028}-\u{202e}\u{2060}-\u{206f}\u{3164}\u{fe00}-\u{fe0f}\u{feff}\u{ffa0}\u{fff9}-\u{fffb}\u{e0000}-\u{e0fff}]/gu;

/** A name from outside, for reading: what would not draw is written out as `\\u{202e}`. */
export const shown = (text: string) => text.replace(HIDDEN, (c) => `\\u{${c.codePointAt(0)!.toString(16)}}`);
