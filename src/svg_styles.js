// Servo 0.9 draws inline SVG without the page's stylesheets, although it computes them.
// Copy the computed values onto the elements so they are drawn.
(() => {
  const PROPS = ['fill', 'fill-opacity', 'stroke', 'stroke-width', 'stroke-opacity', 'stroke-dasharray',
    'opacity', 'font-family', 'font-size', 'font-weight', 'letter-spacing'];
  // The SVG renderer does not read color(srgb ...), which color-mix() computes to.
  const plain = v => v.replace(/color\(srgb ([\d.e-]+) ([\d.e-]+) ([\d.e-]+)(?: \/ ([\d.e-]+))?\)/g,
    (_, r, g, b, a = 1) => `rgba(${Math.round(r * 255)},${Math.round(g * 255)},${Math.round(b * 255)},${a})`);
  let redraws = 0;
  const apply = () => {
    const stale = new Set();
    for (const el of document.querySelectorAll('svg, svg *')) {
      const style = getComputedStyle(el);
      for (const name of PROPS) {
        const value = plain(style.getPropertyValue(name));
        // Defaults are skipped: writing them back has no effect and SVG text is fragile.
        const isDefault = value === 'normal' || (value === 'none' && name !== 'fill');
        if (value && !isDefault && el.getAttribute(name) !== value) {
          el.setAttribute(name, value);
          let root = el;
          while (root.ownerSVGElement || root.parentElement?.closest('svg')) {
            root = root.ownerSVGElement || root.parentElement.closest('svg');
          }
          stale.add(root);
        }
      }
    }
    // Servo only redraws a drawing when its outermost <svg> element changes.
    for (const root of stale) root.setAttribute('data-redraw', ++redraws);
  };
  let queued = false;
  const schedule = () => {
    if (queued) return;
    queued = true;
    requestAnimationFrame(() => { queued = false; apply(); });
  };
  const start = () => {
    // Only new nodes and class changes, so the attributes written above do not retrigger it.
    new MutationObserver(schedule).observe(document.documentElement,
      { subtree: true, childList: true, attributes: true, attributeFilter: ['class'] });
    schedule();
  };
  if (document.readyState === 'loading') addEventListener('DOMContentLoaded', start);
  else start();
})();
