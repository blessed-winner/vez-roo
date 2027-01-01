export const categories = ["Videos","Audio","Images","Documents","Archives","Programs","Other"];
const extMap = {
  Videos:"mp4 webm mkv avi mov m4v", Audio:"mp3 wav flac aac m4a ogg opus",
  Images:"jpg jpeg png gif webp svg avif bmp", Documents:"pdf txt md doc docx xlsx csv pptx epub",
  Archives:"zip 7z rar tar gz bz2 xz", Programs:"exe msi msix appx"
};

export function category(name) {
  const ext = name?.split(".").at(-1)?.toLowerCase();
  return categories.find(group => extMap[group]?.split(" ").includes(ext)) || "Other";
}

export const numeric = value => value == null || value === "" ? 0 : Math.max(0, Number(value) || 0);
export const active = job => ["Resolving","Transferring","Checking","Publishing","Pausing","Canceling"].includes(job.state);

export function progress(job) {
  const total = job.total == null ? null : numeric(job.total);
  const received = numeric(job.received);
  const known = total > 0;
  return {
    total, received, known,
    percent: known ? Math.min(100, Math.round(received / total * 100)) : (total === 0 && job.state === "Complete" ? 100 : null),
    fill: known ? Math.min(100, received / total * 100) : 0,
    reused: known && job.state !== "Paused" ? Math.min(numeric(job.reused), received, total) / total * 100 : 0
  };
}

export function bytes(value) {
  const number = numeric(value);
  const [divisor, label] = number >= 1e12 ? [1e12,"TB"] : number >= 1e9 ? [1e9,"GB"] : number >= 1e6 ? [1e6,"MB"] : number >= 1e3 ? [1e3,"KB"] : [1,"B"];
  return new Intl.NumberFormat("en-US", {maximumFractionDigits: label === "GB" ? 2 : 1}).format(number / divisor) + " " + label;
}

export function eta(value) {
  if (value == null) return "";
  const seconds = Math.round(numeric(value));
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  const remainder = seconds % 60;
  return ([hours && hours+"h", minutes && minutes+"m", (remainder || !seconds) && remainder+"s"].filter(Boolean).join(" ") || "0s") + " left";
}

export function jobDate(job) {
  return job.completedLocal ? new Date(job.completedLocal) : new Date(numeric(job.updatedAt) * 1000);
}

export function todayBounds(clock) {
  const start = new Date(clock.getFullYear(), clock.getMonth(), clock.getDate());
  const end = new Date(clock.getFullYear(), clock.getMonth(), clock.getDate()+1);
  return {from: +start / 1000, until: +end / 1000};
}

export function linkName(raw) {
  try {
    const url = new URL(raw);
    if (!["https:","http:"].includes(url.protocol) || url.username || url.password) return "";
    let leaf = decodeURIComponent(url.pathname.split("/").at(-1) || "").replaceAll(String.fromCharCode(92),"/").split("/").at(-1).split(":")[0];
    leaf = leaf.replace(/[<>"|?*\u0000-\u001f\u007f\u202a-\u202e\u2066-\u2069]/g,"").replace(/^[. ]+|[. ]+$/g,"");
    if (/^(con|prn|aux|nul|conin\$|conout\$|com[1-9\u00b9\u00b2\u00b3]|lpt[1-9\u00b9\u00b2\u00b3])(?:[. ]|$)/i.test(leaf)) leaf="";
    if (leaf.length > 180) {
      const suffix = /\.[a-z0-9]{1,20}$/i.exec(leaf)?.[0] || "";
      leaf = leaf.slice(0, 180 - suffix.length).replace(/[. ]+$/g,"") + suffix;
    }
    return leaf || "download.bin";
  } catch { return ""; }
}

export function stateText(job) {
  return {Checking:"Verifying",Publishing:"Saving",Deferred:"Queued \u00b7 Start when ready",Queued:"Queued",Waiting:"Waiting to retry",
    Resolving:"Connecting",Pausing:"Pausing",Canceling:"Canceling",Attention:"Needs attention",Failed:"Failed",Canceled:"Canceled"}[job.state] || job.state;
}
