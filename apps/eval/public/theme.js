// Runs before first paint. The tab keeps its last theme; a new session
// waits briefly for the saved one so a light theme does not flash dark.
{
  const saved = sessionStorage.getItem("eval-theme");
  const root = document.documentElement;
  root.dataset.theme = saved === "light" ? "light" : "dark";
  if (!saved && (location.hash.length > 1 || sessionStorage.getItem("eval-session"))) root.dataset.themePending = "";
}
