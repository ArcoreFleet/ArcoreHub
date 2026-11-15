// Applies the saved theme before first paint, so a light-theme user never sees a dark
// flash. Dark is the default. A classic script served from the Hub's own origin, as
// the content security policy allows no inline script. Kept in step with src/theme.ts.
(function () {
  var theme = "dark";
  try {
    var saved = localStorage.getItem("arcore.theme");
    if (saved === "light" || saved === "dark") theme = saved;
  } catch (e) {
    /* storage unavailable: keep the default */
  }
  document.documentElement.dataset.theme = theme;
})();
