// The page half of the extension channel (`extension` in the UI crate, which
// injects this as an initialization script; the contract is in its docs).
//
// Once the document has been parsed it asks the shell for the extensions, and the
// shell drives it through `__windhawkExtensions`: `run` starts an extension's
// script with its port, `deliver` hands a port a message from the mod, and `close`
// ends a port when the mod unregisters. What scripts post goes back as batches of
// `[extension, message]` pairs, one batch in flight at a time, which keeps the
// messages in the order they were posted.
(function () {
  'use strict';
  if (window.__windhawkExtensions) {
    return;
  }

  var ports = new Map();
  var outbox = [];
  var sending = false;
  var attached = false;

  // The Tauri API global can arrive after this script runs, so a call waits for it.
  function invoke(command, args) {
    return new Promise(function (resolve, reject) {
      (function attempt() {
        var tauri = window.__TAURI__;
        if (!tauri) {
          setTimeout(attempt, 16);
          return;
        }
        try {
          tauri.core.invoke(command, args).then(resolve, reject);
        } catch (e) {
          reject(e);
        }
      })();
    });
  }

  function flush() {
    if (sending || outbox.length === 0) {
      return;
    }
    var batch = outbox;
    outbox = [];
    sending = true;
    function next() {
      sending = false;
      flush();
    }
    invoke('wh_extension_post', { messages: batch }).then(next, next);
  }

  // The shell reads a batch as JSON, which has no way to carry an unpaired
  // surrogate, so each becomes U+FFFD.
  var LONE_SURROGATE = /[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/g;

  function wellFormed(text) {
    return text.replace(LONE_SURROGATE, '\uFFFD');
  }

  var DELIVER = Symbol('deliver');
  var CLOSE = Symbol('close');

  class WindhawkExtensionPort extends EventTarget {
    #id;
    #queue = [];
    #started = false;
    #closed = false;
    #handlers = { message: null, close: null };

    constructor(id) {
      super();
      this.#id = id;
      for (var type of ['message', 'close']) {
        super.addEventListener(type, (event) => {
          var handler = this.#handlers[event.type];
          if (handler) {
            handler.call(this, event);
          }
        });
      }
    }

    postMessage(message) {
      if (typeof message !== 'string') {
        throw new TypeError('windhawkExtension.postMessage takes a string');
      }
      if (this.#closed) {
        return;
      }
      outbox.push([this.#id, wellFormed(message)]);
      flush();
    }

    get onmessage() {
      return this.#handlers.message;
    }

    set onmessage(handler) {
      this.#handlers.message = typeof handler === 'function' ? handler : null;
      if (this.#handlers.message) {
        this.#start();
      }
    }

    get onclose() {
      return this.#handlers.close;
    }

    set onclose(handler) {
      this.#handlers.close = typeof handler === 'function' ? handler : null;
    }

    addEventListener(type, listener, options) {
      super.addEventListener(type, listener, options);
      if (type === 'message') {
        this.#start();
      }
    }

    // Messages are held until the script first listens for them, and released
    // after its synchronous setup, so every listener it adds there sees the first.
    #start() {
      if (this.#started) {
        return;
      }
      this.#started = true;
      queueMicrotask(() => this.#drain());
    }

    #drain() {
      while (this.#queue.length > 0 && !this.#closed) {
        this.dispatchEvent(new MessageEvent('message', { data: this.#queue.shift() }));
      }
    }

    [DELIVER](text) {
      if (this.#closed) {
        return;
      }
      this.#queue.push(text);
      if (this.#started) {
        this.#drain();
      }
    }

    [CLOSE]() {
      this.#closed = true;
      this.#queue = [];
      this.dispatchEvent(new Event('close'));
    }
  }

  // A script sent before this document asked for the extensions comes again with
  // the answer. What the script throws is returned, for the shell to report.
  function run(id, script) {
    if (!attached || ports.has(id)) {
      return;
    }
    var port = new WindhawkExtensionPort(id);
    ports.set(id, port);
    try {
      script.call(window, port);
    } catch (e) {
      console.error(e);
      return String(e);
    }
  }

  function deliver(id, text) {
    var port = ports.get(id);
    if (port) {
      port[DELIVER](text);
    }
  }

  function close(id) {
    var port = ports.get(id);
    if (port) {
      ports.delete(id);
      port[CLOSE]();
    }
  }

  Object.defineProperty(window, '__windhawkExtensions', {
    value: Object.freeze({ run: run, deliver: deliver, close: close }),
  });

  document.addEventListener('DOMContentLoaded', function () {
    attached = true;
    invoke('wh_extension_attach').catch(function () {});
  });
})();
