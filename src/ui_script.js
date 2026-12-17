// BO1 Zombies Local UI — Single Player & Multijugador WebRTC P2P Directo (sin relay)
// "Unirse a sala": fila dentro del menu GAME SETUP, justo debajo de Multiplayer,
// con el mismo estilo que Single player / Multiplayer (choices.css + game-text.js).
(function () {
  if (window.__bo1LocalBoot) return;
  window.__bo1LocalBoot = true;
  var OFFER_PREFIX = "BO1O-";
  var ANSWER_PREFIX = "BO1A-";
  // Silenciar llamadas a /usage si existiera algun script legado
  var origFetch = window.fetch;
  if (typeof origFetch === "function") {
    window.fetch = function (input, init) {
      try {
        var url =
          typeof input === "string" ? input : (input && input.url) || "";
        if (url.indexOf("workers.dev/usage") !== -1) {
          return Promise.resolve(
            new Response("{}", {
              status: 200,
              headers: { "Content-Type": "application/json" },
            }),
          );
        }
      } catch (e) {}
      return origFetch.apply(this, arguments);
    };
  }
  // =========================================================================
  // Windowed Fullscreen nativo (Borderless): Alt+Enter, F11 y checkbox Fullscreen
  // =========================================================================
  function setNativeFullscreen(mode) {
    try {
      origFetch("/__local_api/fullscreen", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ mode: mode || "toggle" }),
      }).catch(function () {});
    } catch (e) {}
  }
  window.addEventListener(
    "keydown",
    function (ev) {
      if (
        (ev.altKey && (ev.key === "Enter" || ev.code === "Enter")) ||
        ev.key === "F11"
      ) {
        ev.preventDefault();
        ev.stopPropagation();
        setNativeFullscreen("toggle");
      }
    },
    true,
  );
  if (
    typeof Element !== "undefined" &&
    Element.prototype &&
    typeof Element.prototype.requestFullscreen === "function"
  ) {
    var origReqFs = Element.prototype.requestFullscreen;
    Element.prototype.requestFullscreen = function () {
      setNativeFullscreen("on");
      try {
        return origReqFs.apply(this, arguments);
      } catch (e) {
        return Promise.resolve();
      }
    };
  }
  if (
    typeof Document !== "undefined" &&
    Document.prototype &&
    typeof Document.prototype.exitFullscreen === "function"
  ) {
    var origExitFs = Document.prototype.exitFullscreen;
    Document.prototype.exitFullscreen = function () {
      setNativeFullscreen("off");
      try {
        return origExitFs.apply(this, arguments);
      } catch (e) {
        return Promise.resolve();
      }
    };
  }
  document.addEventListener(
    "change",
    function (ev) {
      var t = ev.target;
      if (t && (t.id === "coop-fullscreen-box" || t.id === "fullscreen")) {
        setNativeFullscreen(t.checked ? "on" : "off");
      }
    },
    true,
  );
  // =========================================================================
  // Codec compacto de tokens P2P (deflate-raw + base64url, con fallback JSON)
  // =========================================================================
  function bytesToBase64Url(bytes) {
    var bin = "";
    var chunk = 0x8000;
    for (var i = 0; i < bytes.length; i += chunk) {
      bin += String.fromCharCode.apply(null, bytes.subarray(i, i + chunk));
    }
    return btoa(bin).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  }
  function base64UrlToBytes(str) {
    var b64 = str.replace(/-/g, "+").replace(/_/g, "/");
    while (b64.length % 4) b64 += "=";
    var bin = atob(b64);
    var out = new Uint8Array(bin.length);
    for (var i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
    return out;
  }
  async function encodeToken(prefix, obj) {
    var raw = new TextEncoder().encode(JSON.stringify(obj));
    if (typeof CompressionStream === "function") {
      try {
        var cs = new CompressionStream("deflate-raw");
        var writer = cs.writable.getWriter();
        writer.write(raw);
        writer.close();
        var compressed = new Uint8Array(
          await new Response(cs.readable).arrayBuffer(),
        );
        return prefix + "Z" + bytesToBase64Url(compressed);
      } catch (e) {}
    }
    return prefix + "J" + bytesToBase64Url(raw);
  }
  async function decodeToken(expectedPrefix, text) {
    var clean = String(text || "").replace(/\s+/g, "");
    if (!clean) throw new Error("Pega el codigo primero.");
    if (clean.indexOf(expectedPrefix) !== 0) {
      var expectedName =
        expectedPrefix === OFFER_PREFIX
          ? "Oferta (" + OFFER_PREFIX + "...)"
          : "Respuesta (" + ANSWER_PREFIX + "...)";
      throw new Error("Codigo invalido. Se esperaba una " + expectedName + ".");
    }
    var mode = clean.charAt(expectedPrefix.length);
    var payload = clean.slice(expectedPrefix.length + 1);
    var bytes = base64UrlToBytes(payload);
    var jsonText;
    if (mode === "Z") {
      if (typeof DecompressionStream !== "function") {
        throw new Error("Este navegador no soporta descompresion P2P.");
      }
      var ds = new DecompressionStream("deflate-raw");
      var writer = ds.writable.getWriter();
      writer.write(bytes);
      writer.close();
      jsonText = await new Response(ds.readable).text();
    } else if (mode === "J") {
      jsonText = new TextDecoder().decode(bytes);
    } else {
      throw new Error("Formato de codigo P2P no reconocido.");
    }
    return JSON.parse(jsonText);
  }
  async function copyText(text, btn, defaultLabel) {
    try {
      await navigator.clipboard.writeText(text);
      btn.textContent = "Copiado";
      setTimeout(function () {
        btn.textContent = defaultLabel;
      }, 1600);
      return true;
    } catch (e) {
      return false;
    }
  }
  function injectStyles() {
    if (document.getElementById("bo1-p2p-style")) return;
    var st = document.createElement("style");
    st.id = "bo1-p2p-style";
    st.textContent = [
      /* Fila "Unirse a sala" en GAME SETUP: hereda el look de las filas Single player /
   Multiplayer (#flow-choices button en choices.css: banda oscura, capitales, 40px
   de menu). Solo se anade el hover de las filas y el fallback de fuente. */
      "#flow-choices #bo1-join-choice-btn:hover { background:#3c3c3cc0; }",
      "#flow-choices #bo1-join-choice-btn b { font-family:var(--condensed); text-transform:uppercase; }",
      "#flow-choices #bo1-join-choice-btn small { font-family:var(--condensed); }",
      "#bo1-join-choice-btn[hidden] { display:none !important; }",
      /* Phones: misma fila alta con descripcion que las radios (choices.css @media 859px) */
      "@media (max-width:859px) { #flow-choices #bo1-join-choice-btn { flex-direction:column; align-items:flex-start; justify-content:center; gap:5px; height:auto; min-height:58px; padding:9px 12px 9px 16px; font-size:22px; } #flow-choices #bo1-join-choice-btn small { opacity:.85; } }",
      /* Modal Unirse a sala */
      "#bo1-join-modal { position:fixed; inset:0; z-index:99999; display:none; align-items:center; justify-content:center; background:rgba(0,0,0,.82); backdrop-filter:blur(3px); font-family:'Segoe UI',system-ui,sans-serif; color:#eee; }",
      "#bo1-join-modal.open { display:flex; }",
      ".bo1-modal-card { box-sizing:border-box; width:min(520px,92vw); background:#111215; border:1px solid #3a3a3f; border-top:2px solid #ff3b2b; padding:22px 24px 20px; box-shadow:0 20px 60px rgba(0,0,0,.8); }",
      ".bo1-modal-head { display:flex; align-items:center; justify-content:space-between; margin-bottom:10px; }",
      ".bo1-modal-head h2 { margin:0; font-size:1.15rem; letter-spacing:.12em; text-transform:uppercase; color:#fff; }",
      ".bo1-modal-close { background:none; border:0; color:#aaa; font-size:24px; line-height:1; cursor:pointer; padding:2px 6px; }",
      ".bo1-modal-close:hover { color:#fff; }",
      ".bo1-modal-hint { margin:0 0 12px; font-size:.86rem; color:#bdbdbd; line-height:1.45; }",
      ".bo1-textarea { width:100%; box-sizing:border-box; min-height:84px; padding:9px 10px; background:#1c1d21; color:#f0f0f0; border:1px solid #555; font:12px/1.4 Consolas,monospace; resize:vertical; }",
      ".bo1-textarea:focus { outline:none; border-color:#ff3b2b; }",
      ".bo1-btn-primary { display:inline-block; width:100%; margin-top:12px; padding:11px 14px; background:#ff3b2b; color:#fff; border:0; font:600 .95rem 'Segoe UI',system-ui,sans-serif; letter-spacing:.14em; text-transform:uppercase; cursor:pointer; }",
      ".bo1-btn-primary:hover { background:#e32e20; }",
      ".bo1-btn-primary:disabled { background:#333; color:#888; cursor:default; }",
      ".bo1-btn-sec { padding:8px 12px; background:#232429; color:#eee; border:1px solid #555; border-bottom:2px solid #ff3b2b; font:600 .8rem 'Segoe UI',system-ui,sans-serif; letter-spacing:.1em; text-transform:uppercase; cursor:pointer; white-space:nowrap; }",
      ".bo1-btn-sec:hover { background:#32343c; color:#fff; }",
      ".bo1-btn-sec:disabled { opacity:.5; cursor:default; }",
      ".bo1-err { margin:8px 0 0; font-size:.82rem; color:#ff8a80; min-height:1.1em; }",
      /* Panel P2P integrado dentro de #coop-lobby .card */
      "#bo1-p2p-box { margin:8px 0 14px; padding:12px 14px; background:rgba(24,24,28,.92); border:1px solid #444; border-left:3px solid #ff3b2b; }",
      ".bo1-p2p-head { display:flex; align-items:center; justify-content:space-between; gap:8px; margin-bottom:8px; }",
      ".bo1-p2p-title { font-size:.8rem; font-weight:700; letter-spacing:.12em; text-transform:uppercase; color:#fff; }",
      ".bo1-p2p-badge { font-size:.74rem; color:#9fdc9f; letter-spacing:.04em; }",
      ".bo1-p2p-badge.wait { color:#ffd180; }",
      ".bo1-p2p-step { margin:8px 0 4px; font-size:.78rem; color:#cfcfcf; }",
      ".bo1-p2p-row { display:flex; gap:8px; align-items:center; }",
      ".bo1-p2p-input { flex:1; min-width:0; box-sizing:border-box; padding:7px 9px; background:#141518; color:#eee; border:1px solid #555; font:12px Consolas,monospace; }",
      ".bo1-p2p-input:focus { outline:none; border-color:#ff3b2b; }",
      ".bo1-p2p-actions { display:flex; gap:8px; flex-wrap:wrap; margin-top:10px; }",
      ".bo1-p2p-ok { font-size:.84rem; color:#9fdc9f; margin:4px 0 0; }",
      "#bo1-lobby-back { float:right; margin-top:2px; padding:4px 10px; background:#222; color:#ccc; border:1px solid #555; font:600 .72rem 'Segoe UI',system-ui,sans-serif; letter-spacing:.1em; text-transform:uppercase; cursor:pointer; }",
      "#bo1-lobby-back:hover { color:#fff; border-color:#ff3b2b; }",
    ].join("\n");
    (document.head || document.documentElement).appendChild(st);
  }
  // =========================================================================
  // 1. Pantalla de inicio (/bsz/): Single Player / Multijugador + Unirse P2P
  // =========================================================================
  function ensureJoinModal() {
    var existing = document.getElementById("bo1-join-modal");
    if (existing) return existing;
    if (!document.body) return null;
    var modal = document.createElement("div");
    modal.id = "bo1-join-modal";
    modal.innerHTML = [
      '<div class="bo1-modal-card" role="dialog" aria-modal="true" aria-label="Unirse a sala P2P">',
      '  <div class="bo1-modal-head">',
      "    <h2>Unirse a partida (P2P)</h2>",
      '    <button type="button" class="bo1-modal-close" id="bo1-join-close">&times;</button>',
      "  </div>",
      '  <p class="bo1-modal-hint">Pega aqui el codigo de <b>Oferta</b> (empieza con <code>BO1O-</code>) que te envio el Host. Al unirte se generara tu codigo de Respuesta para devolverselo.</p>',
      '  <textarea class="bo1-textarea" id="bo1-join-offer-input" placeholder="BO1O-..."></textarea>',
      '  <button type="button" class="bo1-btn-primary" id="bo1-join-go">Unirse a la sala</button>',
      '  <p class="bo1-err" id="bo1-join-err"></p>',
      "</div>",
    ].join("\n");
    document.body.appendChild(modal);
    var closeBtn = document.getElementById("bo1-join-close");
    var offerInput = document.getElementById("bo1-join-offer-input");
    var goBtn = document.getElementById("bo1-join-go");
    var errEl = document.getElementById("bo1-join-err");
    function closeModal() {
      modal.classList.remove("open");
    }
    closeBtn.onclick = closeModal;
    modal.addEventListener("click", function (ev) {
      if (ev.target === modal) closeModal();
    });
    goBtn.onclick = async function () {
      errEl.textContent = "";
      goBtn.disabled = true;
      goBtn.textContent = "Conectando...";
      try {
        var offer = await decodeToken(OFFER_PREFIX, offerInput.value);
        if (!offer || !offer.code || !offer.metadata || !offer.sdp) {
          throw new Error("La Oferta esta incompleta o danada.");
        }
        var buildResp = await origFetch("/bsz/coop-build.json", {
          cache: "no-store",
        });
        var build = await buildResp.json();
        var mapInfo = (build.maps || []).find(function (m) {
          return m.zone === offer.metadata.map;
        });
        if (!mapInfo || !mapInfo.slug) {
          throw new Error(
            "Mapa desconocido en la Oferta: " + offer.metadata.map,
          );
        }
        var regResp = await origFetch("/__local_api/p2p/join_offer", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(offer),
        });
        var regJson = await regResp.json();
        if (!regResp.ok || !regJson.ok) {
          throw new Error(regJson.error || "No se pudo registrar la Oferta.");
        }
        location.href =
          "/bsz/" +
          encodeURIComponent(mapInfo.slug) +
          "?room=" +
          encodeURIComponent(offer.code);
      } catch (e) {
        errEl.textContent =
          e && e.message ? e.message : "Error al procesar la Oferta.";
        goBtn.disabled = false;
        goBtn.textContent = "Unirse a la sala";
      }
    };
    return modal;
  }
  // Rotulo con la misma fuente de sprite del menu (game-text.js, hermano de
  // choices.css). Si el modulo no esta disponible, queda el texto plano con la
  // fuente condensed de fallback: la fila nunca se rompe.
  function upgradeJoinLabel(btn) {
    if (btn.dataset.bo1GameText === "1") return;
    btn.dataset.bo1GameText = "1";
    try {
      var sheet = document.querySelector("link[data-choices]");
      var base = sheet && sheet.href ? sheet.href : location.href;
      var url = new URL("game-text.js", base).href;
      import(url)
        .then(function (mod) {
          if (!mod || typeof mod.gameText !== "function" || !btn.isConnected)
            return;
          var b = btn.querySelector("b");
          var small = btn.querySelector("small");
          if (b) mod.gameText(b, "Unirse a sala");
          if (small)
            mod.gameText(small, "Pega el codigo de Oferta del Host", {
              font: "text",
            });
        })
        .catch(function () {});
    } catch (e) {}
  }
  function syncLandingJoinUI() {
    var list = document.querySelector("#flow-choices .choices-list");
    var nextBtn = document.getElementById("choice-next");
    var modeGroup = document.getElementById("mode-choice");
    if (!list || !nextBtn || !modeGroup) return;
    injectStyles();
    var modal = ensureJoinModal();
    var joinBtn = document.getElementById("bo1-join-choice-btn");
    if (!joinBtn) {
      joinBtn = document.createElement("button");
      joinBtn.type = "button";
      joinBtn.id = "bo1-join-choice-btn";
      joinBtn.setAttribute("aria-haspopup", "dialog");
      joinBtn.setAttribute("aria-controls", "bo1-join-modal");
      // Misma estructura <b> + <small> que las filas Single player / Multiplayer
      var b = document.createElement("b");
      var small = document.createElement("small");
      b.textContent = "Unirse a sala";
      small.textContent = "Pega el codigo de Oferta del Host";
      joinBtn.appendChild(b);
      joinBtn.appendChild(small);
      // Panel de descripcion derecho del menu (choice-screen.js describe())
      joinBtn.info = [
        "Unirse a sala",
        "Pega el codigo de Oferta (BO1O-...) que te envio el Host para entrar a su sala.",
      ];
      joinBtn.onclick = function () {
        var m = ensureJoinModal() || modal;
        if (!m) return;
        var err = document.getElementById("bo1-join-err");
        var inp = document.getElementById("bo1-join-offer-input");
        if (err) err.textContent = "";
        m.classList.add("open");
        if (inp)
          setTimeout(function () {
            inp.focus();
          }, 20);
      };
      upgradeJoinLabel(joinBtn);
    }
    // Justo debajo de la fila Multiplayer: despues del radiogroup #mode-choice
    // (Multiplayer es su ultima fila). Fuera del grupo para no entrar en su
    // navegacion con flechas ni en su logica de radios.
    if (
      joinBtn.previousElementSibling !== modeGroup ||
      joinBtn.parentNode !== list
    ) {
      modeGroup.insertAdjacentElement("afterend", joinBtn);
    }
    var multiRadio = modeGroup.querySelector('[data-mode="multi"]');
    var isMulti =
      multiRadio && multiRadio.getAttribute("aria-checked") === "true";
    joinBtn.hidden = !isMulti;
  }
  // =========================================================================
  // 2. Lobby Multijugador (#coop-lobby): Intercambio P2P Directo Host / Amigo
  // =========================================================================
  function syncLobbyP2pUI() {
    var lobbyEl = document.getElementById("coop-lobby");
    if (!lobbyEl || lobbyEl.dataset.bo1P2pMounted === "1") return;
    var card = lobbyEl.querySelector(".card");
    var inviteBox = document.getElementById("coop-invite");
    var titleEl = document.getElementById("coop-title");
    if (!card || !inviteBox || !titleEl) return;
    injectStyles();
    lobbyEl.dataset.bo1P2pMounted = "1";
    // Boton volver al menu principal
    if (!document.getElementById("bo1-lobby-back")) {
      var backBtn = document.createElement("button");
      backBtn.type = "button";
      backBtn.id = "bo1-lobby-back";
      backBtn.textContent = "Volver al menu";
      backBtn.onclick = function () {
        try {
          if (globalThis.__kisakLeaveGuard)
            globalThis.__kisakLeaveGuard.leave();
        } catch (e) {}
        location.href = "/bsz/";
      };
      titleEl.insertAdjacentElement("beforebegin", backBtn);
    }
    // Ocultar el enlace localhost de #coop-invite (no sirve fuera de esta PC)
    inviteBox.style.display = "none";
    var box = document.createElement("div");
    box.id = "bo1-p2p-box";
    inviteBox.insertAdjacentElement("afterend", box);
    var joinRoomCode = new URLSearchParams(location.search).get("room");
    if (joinRoomCode) {
      initJoinerPanel(box, joinRoomCode);
    } else {
      initHostPanel(box);
    }
  }
  function initHostPanel(box) {
    box.innerHTML = [
      '<div class="bo1-p2p-head">',
      '  <span class="bo1-p2p-title">Invitar por P2P directo</span>',
      '  <span class="bo1-p2p-badge wait" id="bo1-p2p-badge">Esperando sala...</span>',
      "</div>",
      '<p class="bo1-p2p-step" id="bo1-p2p-step1">1. Copia esta Oferta y enviasela a tu amigo:</p>',
      '<div class="bo1-p2p-row">',
      '  <input class="bo1-p2p-input" id="bo1-offer-out" readonly value="Generando oferta P2P...">',
      '  <button type="button" class="bo1-btn-sec" id="bo1-offer-copy" disabled>Copiar Oferta</button>',
      "</div>",
      '<p class="bo1-p2p-step">2. Pega aqui la Respuesta que te devuelva tu amigo (<code>BO1A-...</code>):</p>',
      '<div class="bo1-p2p-row">',
      '  <input class="bo1-p2p-input" id="bo1-answer-in" placeholder="BO1A-...">',
      '  <button type="button" class="bo1-btn-sec" id="bo1-answer-apply" disabled>Conectar</button>',
      "</div>",
      '<div class="bo1-p2p-actions">',
      '  <button type="button" class="bo1-btn-sec" id="bo1-invite-next" hidden>+ Invitar otro amigo</button>',
      '  <button type="button" class="bo1-btn-sec" id="bo1-offer-regen" hidden>Regenerar Oferta</button>',
      "</div>",
      '<p class="bo1-err" id="bo1-p2p-err"></p>',
      '<p class="bo1-p2p-ok" id="bo1-p2p-ok" hidden></p>',
    ].join("\n");
    var badge = document.getElementById("bo1-p2p-badge");
    var step1 = document.getElementById("bo1-p2p-step1");
    var offerOut = document.getElementById("bo1-offer-out");
    var copyBtn = document.getElementById("bo1-offer-copy");
    var answerIn = document.getElementById("bo1-answer-in");
    var applyBtn = document.getElementById("bo1-answer-apply");
    var nextBtn = document.getElementById("bo1-invite-next");
    var regenBtn = document.getElementById("bo1-offer-regen");
    var errEl = document.getElementById("bo1-p2p-err");
    var okEl = document.getElementById("bo1-p2p-ok");
    var roomCode = null;
    var activePeer = null;
    var activeOfferToken = "";
    var pollTimer = null;
    copyBtn.onclick = function () {
      if (!activeOfferToken) return;
      copyText(activeOfferToken, copyBtn, "Copiar Oferta").then(function (ok) {
        if (!ok) {
          offerOut.focus();
          offerOut.select();
        }
      });
    };
    function stopPoll() {
      if (pollTimer) {
        clearTimeout(pollTimer);
        pollTimer = null;
      }
    }
    async function startOfferFor(peerOverride) {
      stopPoll();
      errEl.textContent = "";
      okEl.hidden = true;
      activeOfferToken = "";
      copyBtn.disabled = true;
      applyBtn.disabled = true;
      nextBtn.hidden = true;
      regenBtn.hidden = true;
      offerOut.value = "Generando oferta P2P (STUN)...";
      badge.className = "bo1-p2p-badge wait";
      badge.textContent = "Preparando...";
      var attempts = 0;
      async function tryCreate() {
        attempts++;
        var payload = peerOverride
          ? { code: roomCode, peer: peerOverride }
          : { code: roomCode };
        var resp = await origFetch("/__local_api/p2p/create_offer", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(payload),
        });
        var data = await resp.json();
        if (!resp.ok || !data.ok) {
          if (
            attempts < 20 &&
            String(data.error || "").indexOf("aun no esta conectado") !== -1
          ) {
            pollTimer = setTimeout(tryCreate, 250);
            return;
          }
          errEl.textContent = data.error || "No se pudo crear la Oferta P2P.";
          badge.textContent = "Error";
          return;
        }
        activePeer = data.peer;
        step1.textContent =
          "1. Copia esta Oferta para Jugador " + activePeer + " y enviasela:";
        var firstReadyAt = null;
        var srflxSeenAt = null;
        async function pollOffer() {
          try {
            var r = await origFetch(
              "/__local_api/p2p/offer?code=" +
                encodeURIComponent(roomCode) +
                "&peer=" +
                activePeer,
              { cache: "no-store" },
            );
            var info = await r.json();
            if (!r.ok || !info.ok) {
              errEl.textContent = info.error || "Error consultando la Oferta.";
              return;
            }
            var now = Date.now();
            if (info.ready) {
              if (!firstReadyAt) firstReadyAt = now;
              if (info.hasSrflx && !srflxSeenAt) srflxSeenAt = now;
              var enough =
                (srflxSeenAt && now - srflxSeenAt >= 350) ||
                now - firstReadyAt >= 2400;
              if (enough) {
                var tokenObj = {
                  code: info.code,
                  peer: info.peer,
                  session: info.session,
                  metadata: info.metadata,
                  sdp: info.sdp,
                  ice: info.ice || [],
                };
                activeOfferToken = await encodeToken(OFFER_PREFIX, tokenObj);
                offerOut.value = activeOfferToken;
                copyBtn.disabled = false;
                applyBtn.disabled = false;
                regenBtn.hidden = false;
                badge.className = "bo1-p2p-badge";
                badge.textContent = "Oferta lista (Jugador " + activePeer + ")";
                return;
              }
            }
            pollTimer = setTimeout(pollOffer, 250);
          } catch (e) {
            errEl.textContent = "Error generando Oferta P2P.";
          }
        }
        pollOffer();
      }
      tryCreate();
    }
    applyBtn.onclick = async function () {
      errEl.textContent = "";
      okEl.hidden = true;
      applyBtn.disabled = true;
      try {
        var ans = await decodeToken(ANSWER_PREFIX, answerIn.value);
        if (!ans || !ans.code || !ans.sdp || !ans.peer) {
          throw new Error("La Respuesta esta incompleta.");
        }
        if (ans.code !== roomCode) {
          throw new Error(
            "Esta Respuesta pertenece a otra sala (" + ans.code + ").",
          );
        }
        var resp = await origFetch("/__local_api/p2p/apply_answer", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(ans),
        });
        var data = await resp.json();
        if (!resp.ok || !data.ok) {
          throw new Error(data.error || "No se pudo aplicar la Respuesta.");
        }
        answerIn.value = "";
        badge.className = "bo1-p2p-badge";
        badge.textContent = "Conectando Jugador " + ans.peer + "...";
        okEl.textContent =
          "Respuesta aplicada para Jugador " +
          ans.peer +
          ". Estableciendo enlace P2P directo...";
        okEl.hidden = false;
        if (ans.peer < 4) {
          nextBtn.textContent = "+ Invitar Jugador " + (ans.peer + 1);
          nextBtn.hidden = false;
        }
      } catch (e) {
        errEl.textContent =
          e && e.message ? e.message : "Error aplicando la Respuesta.";
        applyBtn.disabled = false;
      }
    };
    nextBtn.onclick = function () {
      startOfferFor(null);
    };
    regenBtn.onclick = function () {
      startOfferFor(activePeer);
    };
    // Detectar el codigo de sala en cuanto coop.js llene #coop-link
    function watchRoomCode() {
      var linkEl = document.getElementById("coop-link");
      if (linkEl && linkEl.value) {
        try {
          var u = new URL(linkEl.value, location.href);
          var c = u.searchParams.get("room");
          if (c && c !== roomCode) {
            roomCode = c;
            startOfferFor(2);
            return;
          }
        } catch (e) {}
      }
      setTimeout(watchRoomCode, 200);
    }
    watchRoomCode();
  }
  function initJoinerPanel(box, roomCode) {
    box.innerHTML = [
      '<div class="bo1-p2p-head">',
      '  <span class="bo1-p2p-title">Conexion P2P directa</span>',
      '  <span class="bo1-p2p-badge wait" id="bo1-join-badge">Generando Respuesta...</span>',
      "</div>",
      '<div id="bo1-join-body">',
      '  <p class="bo1-p2p-step">1. Copia esta <b>Respuesta</b> y enviasela al Host:</p>',
      '  <div class="bo1-p2p-row">',
      '    <input class="bo1-p2p-input" id="bo1-answer-out" readonly value="Recopilando candidatos P2P (STUN)...">',
      '    <button type="button" class="bo1-btn-sec" id="bo1-answer-copy" disabled>Copiar Respuesta</button>',
      "  </div>",
      '  <p class="bo1-p2p-step">2. Cuando el Host ya tenga tu Respuesta, pulsa Conectar:</p>',
      '  <div class="bo1-p2p-actions">',
      '    <button type="button" class="bo1-btn-sec" id="bo1-join-connect" disabled>Conectar con el Host</button>',
      "  </div>",
      "</div>",
      '<p class="bo1-p2p-ok" id="bo1-join-ok" hidden>Conectado P2P directo con el Host.</p>',
      '<p class="bo1-err" id="bo1-join-p2p-err"></p>',
    ].join("\n");
    var badge = document.getElementById("bo1-join-badge");
    var bodyEl = document.getElementById("bo1-join-body");
    var ansOut = document.getElementById("bo1-answer-out");
    var copyBtn = document.getElementById("bo1-answer-copy");
    var connectBtn = document.getElementById("bo1-join-connect");
    var okEl = document.getElementById("bo1-join-ok");
    var errEl = document.getElementById("bo1-join-p2p-err");
    var answerToken = "";
    var firstReadyAt = null;
    var srflxSeenAt = null;
    var connected = false;
    copyBtn.onclick = function () {
      if (!answerToken) return;
      copyText(answerToken, copyBtn, "Copiar Respuesta").then(function (ok) {
        if (!ok) {
          ansOut.focus();
          ansOut.select();
        }
      });
    };
    connectBtn.onclick = async function () {
      errEl.textContent = "";
      connectBtn.disabled = true;
      connectBtn.textContent = "Conectando P2P...";
      badge.className = "bo1-p2p-badge wait";
      badge.textContent = "Conectando...";
      try {
        var r = await origFetch("/__local_api/p2p/join_connect", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ code: roomCode }),
        });
        var d = await r.json();
        if (!r.ok || !d.ok)
          throw new Error(d.error || "No se pudo iniciar la conexion P2P.");
        setTimeout(function () {
          if (!connected) {
            connectBtn.disabled = false;
            connectBtn.textContent = "Reintentar conexion";
          }
        }, 4000);
      } catch (e) {
        errEl.textContent = e && e.message ? e.message : "Error al conectar.";
        connectBtn.disabled = false;
        connectBtn.textContent = "Conectar con el Host";
      }
    };
    function watchConnected() {
      var st = document.getElementById("coop-status");
      var friends = document.getElementById("coop-friends");
      var hasRoster = friends && !friends.hidden && friends.children.length > 0;
      var statusOk = st && /Connected to/i.test(st.textContent || "");
      if (hasRoster || statusOk) {
        connected = true;
        badge.className = "bo1-p2p-badge";
        badge.textContent = "Conectado P2P";
        bodyEl.hidden = true;
        okEl.hidden = false;
        return;
      }
      setTimeout(watchConnected, 300);
    }
    watchConnected();
    async function pollAnswer() {
      if (connected) return;
      try {
        var r = await origFetch(
          "/__local_api/p2p/answer?code=" + encodeURIComponent(roomCode),
          { cache: "no-store" },
        );
        var info = await r.json();
        if (r.ok && info.ok && info.ready) {
          var now = Date.now();
          if (!firstReadyAt) firstReadyAt = now;
          if (info.hasSrflx && !srflxSeenAt) srflxSeenAt = now;
          var enough =
            (srflxSeenAt && now - srflxSeenAt >= 350) ||
            now - firstReadyAt >= 2400;
          if (enough) {
            var tokenObj = {
              code: info.code,
              peer: info.peer,
              session: info.session,
              sdp: info.sdp,
              ice: info.ice || [],
            };
            answerToken = await encodeToken(ANSWER_PREFIX, tokenObj);
            ansOut.value = answerToken;
            copyBtn.disabled = false;
            connectBtn.disabled = false;
            badge.className = "bo1-p2p-badge";
            badge.textContent = "Respuesta lista";
            return;
          }
        }
      } catch (e) {
        errEl.textContent = "Error esperando la Respuesta P2P.";
      }
      setTimeout(pollAnswer, 250);
    }
    pollAnswer();
  }
  // =========================================================================
  // Observador global sobre documentElement (soporta document.body.replaceWith)
  // =========================================================================
  function syncAll() {
    syncLandingJoinUI();
    syncLobbyP2pUI();
  }
  document.addEventListener("keydown", function (ev) {
    if (ev.key === "Escape") {
      var m = document.getElementById("bo1-join-modal");
      if (m && m.classList.contains("open")) m.classList.remove("open");
    }
  });
  function boot() {
    syncAll();
    var obs = new MutationObserver(syncAll);
    obs.observe(document.documentElement, {
      childList: true,
      subtree: true,
      attributes: true,
      attributeFilter: ["aria-checked"],
    });
  }
  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", boot);
  } else {
    boot();
  }
})();
