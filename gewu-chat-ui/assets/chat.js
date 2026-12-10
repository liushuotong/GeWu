export function mountChat(root, {onSend} = {}) {
  const form = root.querySelector('[data-chat-form]');
  const input = root.querySelector('[data-chat-input]');
  const send = root.querySelector('[data-chat-send]');
  const log = root.querySelector('[data-chat-log]');
  const statusNode = root.querySelector('[data-chat-status]');
  const doc = root.ownerDocument;
  let toolGroup;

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

  function updateTools({cards, omitted}) {
    if (!log || (!toolGroup && !cards.length)) return;
    if (!toolGroup) {
      const section = el('section', '', 'tool-group');
      const heading = el('h3', '', 'tool-group-title');
      const list = el('div', '', 'tool-list');
      section.append(heading, list);
      log.append(section);
      toolGroup = {heading, list, cards: [], omitted};
    }
    toolGroup.omitted = omitted;
    while (toolGroup.cards.length > cards.length) toolGroup.cards.pop().element.remove();
    for (const [index, card] of cards.entries()) {
      let entry = toolGroup.cards[index];
      if (!entry) {
        const element = el('details', '', 'tool-card');
        const summary = el('summary', '');
        const name = el('span', '', 'tool-name');
        const state = el('span', '', 'tool-state');
        const progress = el('span', '', 'tool-progress');
        const output = el('pre', '', 'tool-output');
        summary.append(name, state, progress);
        element.append(summary, output);
        toolGroup.list.append(element);
        entry = {element, name, state, progress, output};
        toolGroup.cards.push(entry);
      }
      entry.name.textContent = card.tool.replaceAll('_', ' ');
      entry.element.dataset.state = card.finished ? 'finished' : 'running';
      entry.state.textContent = card.finished ? 'Finished' : 'Running';
      entry.progress.textContent = card.progress;
      entry.output.textContent = card.output || (card.finished ? 'No output.' : 'Waiting for output…');
    }
    updateToolHeading();
  }

  function updateToolHeading() {
    const count = toolGroup.cards.length;
    const running = toolGroup.cards.some(({element}) => element.dataset.state === 'running');
    toolGroup.heading.textContent = `${running ? 'Running tools' : 'Tool activity'} · ${count}${toolGroup.omitted ? '+' : ''}`;
  }

  function finishTools() {
    if (!toolGroup) return;
    for (const {element, state, progress, output} of toolGroup.cards) {
      if (element.dataset.state !== 'running') continue;
      element.dataset.state = 'interrupted';
      state.textContent = 'Interrupted';
      progress.textContent = '';
      output.textContent = 'No final tool result was received.';
    }
    updateToolHeading();
    toolGroup = undefined;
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

  return {setEnabled, appendMessage, updateTools, finishTools};
}
