// window.snapjorAPI for macOS: the same contract as preload.js, answered by Rust (src/api.rs).
(() => {
  const { invoke, convertFileSrc } = window.__TAURI__.core;
  const view = window.__TAURI__.webviewWindow.getCurrentWebviewWindow();
  // Rust rejects with plain text, and the pages show `err.message`.
  const call = (channel) => (...args) => invoke('api', { channel, args }).catch((e) => { throw new Error(e); });
  const on = (event) => (callback) => { view.listen(event, (e) => callback(e.payload)); };

  const api = { isElectron: true, platform: 'darwin' };
  const calls = {
    minimize: 'window-minimize', maximize: 'window-maximize', close: 'window-close', quit: 'app-quit',
    hideWindow: 'hide-window', showWindow: 'show-window',
    startDesktopSnip: 'start-desktop-snip', getSnipData: 'get-snip-data', cancelCrossDrag: 'cancel-cross-drag', enterLiveScrollMode: 'enter-live-scroll-mode',
    setSnipperMouseIgnore: 'set-snipper-mouse-ignore', sendScrollStep: 'send-scroll-step',
    startContinuousScroll: 'start-continuous-scroll', stopContinuousScroll: 'stop-continuous-scroll',
    finishSnip: 'finish-snip', cancelSnip: 'cancel-snip', captureSource: 'capture-source',
    showRecorderHud: 'show-recorder-hud', hideRecorderHud: 'hide-recorder-hud',
    updateRecorderHudState: 'update-recorder-hud-state', sendRecorderHudAction: 'recorder-hud-action',
    getWidgetConfig: 'get-widget-config', setWidgetEnabled: 'set-widget-enabled', setWidgetInteractive: 'set-widget-interactive',
    moveWidget: 'move-widget', widgetAction: 'widget-action',
    getAutoStartStatus: 'get-autostart-status', setAutoStart: 'set-autostart',
    getShortcutsConfig: 'get-shortcuts-config', setShortcutsConfig: 'set-shortcuts-config',
    resetShortcutsConfig: 'reset-shortcuts-config', setShortcutsPaused: 'set-shortcuts-paused',
    getCapturesHistory: 'get-captures-history', getCaptureDetail: 'get-capture-detail',
    saveCaptureToHistory: 'save-capture-to-history', updateCaptureInHistory: 'update-capture-in-history',
    togglePinCaptureInHistory: 'toggle-pin-capture-history', deleteCaptureFromHistory: 'delete-capture-from-history',
    clearCapturesHistory: 'clear-captures-history', getSources: 'get-sources',
    copyImageToClipboard: 'copy-image-to-clipboard', copyTextToClipboard: 'copy-text-to-clipboard',
    readImageFromClipboard: 'read-image-from-clipboard',
    getMcpSetupInfo: 'get-mcp-setup-info', installMcpClient: 'install-mcp-client',
    saveFileDialog: 'save-file-dialog', writeFile: 'write-file',
    saveRecording: 'save-recording', discardRecording: 'discard-recording',
    pinImage: 'pin-image', resizePinWindow: 'resize-pin-window', closePinWindow: 'close-pin-window',
    getLanguage: 'get-language', setLanguage: 'set-language', openExternalUrl: 'open-external-url',
    getUpdateSettings: 'get-update-settings', saveUpdateSettings: 'save-update-settings',
    getVersionHistory: 'get-version-history', checkForUpdate: 'check-for-update', applyAppUpdate: 'apply-app-update',
    consumePostUpdateNotice: 'consume-post-update-notice',
    getPhoneSyncStatus: 'phone-sync-get-status', togglePhoneSync: 'phone-sync-toggle',
    updatePhoneSyncConfig: 'phone-sync-update-config', regeneratePhoneSyncToken: 'phone-sync-regenerate-token'
  };
  const events = {
    onCrossDragUpdate: 'cross-drag-update', onLiveScrollCommand: 'live-scroll-command', onSnipCompleted: 'snip-completed',
    onSnipCancelled: 'snip-cancelled', onOpenCombiner: 'open-combiner', onTriggerStartRecording: 'trigger-start-recording',
    onRecorderHudState: 'recorder-hud-state', onRecorderHudAction: 'recorder-hud-action-forward',
    onWidgetStatusChanged: 'widget-status-changed', onWidgetEdgeChanged: 'widget-edge-changed',
    onAutoStartChanged: 'autostart-changed', onMcpHistoryUpdated: 'mcp-history-updated',
    onLanguageChanged: 'language-changed', onPhoneSyncImage: 'phone-sync-image'
  };
  for (const [name, channel] of Object.entries(calls)) api[name] = call(channel);
  for (const [name, event] of Object.entries(events)) api[name] = on(event);

  // The pinned window asks for its picture, so it cannot arrive before the page listens.
  api.onPinImageData = (callback) => { call('get-pin-data')().then((data) => data && callback(data)); };

  // Live screen for scrolling capture: a canvas that answers like the <video> the overlay expects.
  api.openLiveSource = async () => {
    await call('start-live')();
    const canvas = document.createElement('canvas');
    const ctx = canvas.getContext('2d', { willReadFrequently: true });
    let running = true;
    const draw = async () => {
      const data = await invoke('live_frame');
      if (data.byteLength < 8) return false;
      const [w, h] = new Uint32Array(data, 0, 2);
      if (canvas.width !== w || canvas.height !== h) {
        canvas.width = canvas.videoWidth = w;
        canvas.height = canvas.videoHeight = h;
      }
      ctx.putImageData(new ImageData(new Uint8ClampedArray(data, 8), w, h), 0, 0);
      return true;
    };
    const deadline = performance.now() + 4000;
    while (!(await draw())) {
      if (performance.now() > deadline) throw new Error('No live frame');
      await new Promise((r) => setTimeout(r, 30));
    }
    (async () => {
      while (running) {
        await draw().catch((e) => { running = false; console.error('Live frame error:', e); });
        await new Promise((r) => setTimeout(r, 25));
      }
    })();
    return { video: canvas, stream: { getTracks: () => [{ stop: () => { running = false; call('stop-live')(); } }] } };
  };

  // Same shape as MediaRecorder, but macOS writes the MP4 itself.
  api.createRecorder = async () => {
    await call('recorder-start')();
    const recorder = {
      state: 'recording',
      pause() { this.state = 'paused'; call('recorder-pause')().catch((e) => this.onerror?.(e)); },
      resume() { this.state = 'recording'; call('recorder-resume')().catch((e) => this.onerror?.(e)); },
      stop() {
        this.state = 'inactive';
        call('recorder-stop')().then((path) => this.onstop?.({ path, url: convertFileSrc(path) }), (e) => this.onerror?.(e));
      }
    };
    return recorder;
  };

  // Where the button went down or up: the pointer has moved on by the time Rust hears of it.
  let button = null;
  for (const type of ['pointerdown', 'pointerup']) {
    window.addEventListener(type, (e) => { button = { x: e.clientX, y: e.clientY }; }, true);
  }
  api.startCrossDrag = () => call('start-cross-drag')(button);
  api.finishCrossDrag = () => call('finish-cross-drag')(button);

  // One at a time, so an older autosave cannot land after a newer one.
  let last = Promise.resolve();
  for (const name of ['saveCaptureToHistory', 'updateCaptureInHistory', 'togglePinCaptureInHistory', 'deleteCaptureFromHistory', 'clearCapturesHistory']) {
    const send = api[name];
    api[name] = (...args) => {
      const result = last.then(() => send(...args));
      last = result.catch(() => {});
      return result;
    };
  }
  window.snapjorAPI = api;

  // WKWebView here has no confirm(); a synchronous request keeps it blocking for the callers.
  window.confirm = (message) => {
    const request = new XMLHttpRequest();
    request.open('POST', 'snapjor-confirm://localhost/', false);
    request.send(String(message));
    return request.responseText === 'yes';
  };

  // A click-through or unfocused window gets no mouse moves from macOS, so Rust forwards the pointer.
  view.listen('pointer-moved', ({ payload: { x, y, inside } }) => {
    if (!inside) return document.dispatchEvent(new MouseEvent('mouseleave'));
    const target = document.elementFromPoint(x, y) || document.documentElement;
    target.dispatchEvent(new MouseEvent('mousemove', {
      bubbles: true, clientX: x, clientY: y, screenX: window.screenX + x, screenY: window.screenY + y
    }));
  });

  // WebKit ignores -webkit-app-region.
  const DRAG = '.titlebar-drag-region, .pin-card, .drag-region';
  const NO_DRAG = 'button, input, select, textarea, a, label, .pin-toolbar, .pin-ctx-menu, #pin-ctx-menu';
  window.addEventListener('mousedown', (e) => {
    if (e.button !== 0 || !e.target.closest(DRAG) || e.target.closest(NO_DRAG)) return;
    if (e.detail === 1) call('start-dragging')(button);
    else if (e.detail === 2 && view.label === 'main') api.maximize();
  });
})();
