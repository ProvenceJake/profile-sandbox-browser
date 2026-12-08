(() => {
  if (window !== window.top || !["http:", "https:"].includes(location.protocol))
    return;
  const prefix = "[" + PROFILE_NAME + "] ";
  let lastPageTitle;
  function update() {
    const title = document.title;
    if (!document.head || title.startsWith(prefix) || title === lastPageTitle) return;
    // A page may restore its own title. Only decorate it again when it changes.
    lastPageTitle = title;
    document.title = prefix + title;
  }
  document.addEventListener(
    "DOMContentLoaded",
    () => {
      update();
      if (document.head)
        new MutationObserver(update).observe(document.head, {
          subtree: true,
          childList: true,
          characterData: true,
        });
    },
    { once: true },
  );
})();
