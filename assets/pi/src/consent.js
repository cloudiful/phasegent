export function visible(value, limit) {
  return typeof value === "string" && value.length > 0 && value.length <= limit &&
    value.trim() === value && /^[\x20-\x7e\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}。，？！、：；（）]+$/u.test(value) &&
    !/\p{Default_Ignorable_Code_Point}/u.test(value);
}

function wrap(lines, width) {
  const result = [];
  for (const line of lines) {
    let chunk = "";
    let size = 0;
    for (const char of line) {
      const bytes = Buffer.byteLength(char);
      if (size + bytes > width) {
        result.push(chunk);
        chunk = "";
        size = 0;
      }
      chunk += char;
      size += bytes;
    }
    result.push(chunk);
  }
  return result;
}

export async function consent(ctx, title, lines, signal) {
  const output = process.stdout;
  const { columns, rows } = output;
  if (!output.isTTY || !Number.isSafeInteger(columns) || !Number.isSafeInteger(rows) ||
      columns < 40 || rows < 12 || signal.aborted || ctx.mode !== "tui" || ctx.hasUI !== true ||
      typeof ctx.ui?.custom !== "function") return false;
  let handle, terminal, done, frame, timer;
  let closed = false;
  let approved = false;
  function unchanged() {
    return !signal.aborted && output.columns === columns && output.rows === rows &&
      terminal?.columns === columns && terminal.rows === rows;
  }
  function finish(value) {
    if (closed) return;
    closed = true;
    approved = value;
    done?.(value);
  }
  function deny() {
    approved = false;
    finish(false);
  }
  function shown() {
    try {
      const bounds = handle?.getBounds();
      return frame && unchanged() && handle.isFocused() && !handle.isHidden() &&
        bounds?.width === columns && bounds.height === frame.length &&
        bounds.col === 0 && bounds.row >= 2 && bounds.row + bounds.height <= rows - 2;
    } catch {
      return false;
    }
  }
  try {
    output.on("resize", deny);
    process.on("SIGWINCH", deny);
    signal.addEventListener("abort", deny, { once: true });
    const result = await ctx.ui.custom((tui, _theme, _keys, close) => {
      terminal = tui.terminal;
      done = close;
      if (closed || !unchanged()) close(false);
      return {
        invalidate() {},
        render(width) {
          if (closed || !unchanged() || width !== columns) {
            queueMicrotask(deny);
            return [];
          }
          if (!frame) {
            const content = wrap([title, "", ...lines, "", "y: approve   Enter/Esc: deny"], width - 4);
            if (content.length > rows - 4) {
              queueMicrotask(deny);
              return [];
            }
            frame = content.map((line) => `  ${line}`);
          }
          return frame;
        },
        handleInput(key) {
          if (key !== "y" || timer || !shown()) return deny();
          timer = setTimeout(() => finish(!closed && shown()), 50);
        },
        dispose() {
          if (!closed) deny();
        },
      };
    }, {
      overlay: true,
      overlayOptions: { width: "100%", margin: { top: 2, bottom: 2 } },
      blocked: { kind: "permission", message: title },
      onHandle: (overlay) => { handle = overlay; },
    });
    return result === true && approved && unchanged() && ctx.mode === "tui" && ctx.hasUI === true;
  } catch {
    return false;
  } finally {
    closed = true;
    clearTimeout(timer);
    output.off("resize", deny);
    process.off("SIGWINCH", deny);
    signal.removeEventListener("abort", deny);
  }
}
