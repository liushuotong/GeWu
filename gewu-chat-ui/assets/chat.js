export function mountChat(root, {onSend} = {}) {
  const form = root.querySelector('[data-chat-form]');
  const input = root.querySelector('[data-chat-input]');
  const send = root.querySelector('[data-chat-send]');
  const log = root.querySelector('[data-chat-log]');
  const statusNode = root.querySelector('[data-chat-status]');
  const doc = root.ownerDocument;

  function el(tag, text, className) {
    const node = doc.createElement(tag);
    node.textContent = text;
    if (className) node.className = className;
    return node;
  }

  function setEnabled(enabled, status) {
    if (input && !input.hasAttribute('data-chat-keep-draft')) input.disabled = !enabled;
    if (send) send.disabled = !enabled;
    if (statusNode && status !== undefined) statusNode.textContent = status;
  }

  function appendMessage(speaker, text, options = {}) {
    if (!log) return;
    const {error = false, html} = typeof options === 'boolean' ? {error: options} : options;
    const entry = el('p', '', 'chat-entry');
    entry.dataset.speaker = speaker;
    if (error) entry.dataset.error = 'true';
    entry.append(el('span', `${speaker}:`, 'chat-speaker'));
    if (html) {
      entry.dataset.format = 'html';
      const body = el('div', '', 'chat-body chat-html');
      body.innerHTML = html;
      entry.append(body);
    } else {
      entry.append(doc.createTextNode(text));
    }
    log.append(entry);
  }

  if (form && input && onSend) {
    const submit = event => {
      event.preventDefault();
      if (input.disabled || onSend(input.value.trim()) === false) return;
      input.value = '';
      input.dispatchEvent(new Event('input', {bubbles: true}));
    };
    form.addEventListener('submit', submit);
    if (form.hasAttribute('data-chat-enter-sends')) {
      input.addEventListener('keydown', event => {
        if (event.key === 'Enter' && !event.shiftKey && !event.isComposing) submit(event);
      });
    }
  }

  return {setEnabled, appendMessage};
}

/**
 * Mount a server-rendered transcript (`gewu_chat_ui::render` HTML).
 *
 * The server owns the markup; this only swaps the block or tool card that
 * changed, keeping the surrounding DOM and its scroll position intact. A
 * missing target means the client drifted, so `onDrift` asks for a full
 * replay. `onToggle` reports thought/tool/group expansion clicks.
 */
export function mountTranscript(log, {onDrift, onToggle, onAnswer} = {}) {
  const doc = log.ownerDocument;

  function fromHtml(html) {
    const template = doc.createElement('template');
    template.innerHTML = html;
    return template.content.firstElementChild;
  }

  function blockNode(index) {
    return log.querySelector(`.block[data-block="${Number(index)}"]`);
  }

  function cardNode(first) {
    return log.querySelector(`.tool-card[data-card="${Number(first)}"]`);
  }

  function thoughtScroll(node) {
    const body = node.querySelector('.thought-body');
    if (!body) return null;
    return {
      top: body.scrollTop,
      follow: body.scrollHeight - body.scrollTop - body.clientHeight <= 24,
    };
  }

  function restoreThoughtScroll(node, saved) {
    if (!saved) return;
    const body = node.querySelector('.thought-body');
    if (!body) return;
    if (saved.follow) {
      body.scrollTop = body.scrollHeight;
      return;
    }
    body.scrollTop = Math.min(saved.top, Math.max(0, body.scrollHeight - body.clientHeight));
  }

  function replaceBlock(index, html) {
    const block = blockNode(index);
    const node = fromHtml(html);
    if (!node || !block) {
      onDrift?.();
      return;
    }
    const saved = thoughtScroll(block);
    block.replaceWith(node);
    restoreThoughtScroll(node, saved);
  }

  function appendBlock(index, html) {
    if (blockNode(index) || cardNode(index)) {
      onDrift?.();
      return;
    }
    const node = fromHtml(html);
    if (!node) {
      onDrift?.();
      return;
    }
    node.classList.add('enter');
    log.append(node);
  }

  /** Replace a block that exists, or append a new one at the transcript end. */
  function applyBlock(index, html) {
    if (blockNode(index)) replaceBlock(index, html);
    else appendBlock(index, html);
  }

  function applyToolCard(first, html) {
    const card = cardNode(first);
    const fresh = fromHtml(html);
    if (!fresh) {
      onDrift?.();
      return;
    }
    if (!card) {
      fresh.classList.add('enter');
      log.append(fresh);
      return;
    }
    // Swap the card's contents in place: keeping the `.tool-card` node
    // avoids re-triggering its entry animation or moving the scroll.
    const saved = thoughtScroll(card);
    card.replaceChildren(...fresh.childNodes);
    restoreThoughtScroll(card, saved);
  }

  function setHtml(html) {
    const scrolls = [];
    for (const block of log.querySelectorAll('.block.thought')) {
      if (!block.querySelector('.thought-body')) continue;
      scrolls.push({block: block.dataset.block, ...thoughtScroll(block)});
    }
    log.innerHTML = html;
    for (const entry of scrolls) {
      const block = blockNode(entry.block);
      if (block) restoreThoughtScroll(block, entry);
    }
  }

  // Question forms need an answering front-end; without one, keep the
  // browser from navigating away on submit.
  log.addEventListener('submit', event => {
    const form = event.target.closest?.('.question-form');
    if (!form) return;
    event.preventDefault();
    onAnswer?.({
      request: form.dataset.request,
      block: Number(form.dataset.block),
      answers: [],
      form,
    });
  });

  log.addEventListener('click', event => {
    const control = event.target.closest?.('[data-action]');
    if (!control || !log.contains(control)) return;
    const {action, block} = control.dataset;
    if (action !== 'toggle_thought' && action !== 'toggle_tool' && action !== 'toggle_group') return;
    event.preventDefault();
    onToggle?.(action, Number(block));
  });

  return {setHtml, applyBlock, replaceBlock, appendBlock, applyToolCard};
}
