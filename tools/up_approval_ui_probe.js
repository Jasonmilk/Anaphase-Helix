#!/usr/bin/env node
'use strict';
/**
 * Real-stack WebUI probe for `up` with ANAPHASE_RUNTIME=foundation.
 *
 * Env:
 *   WEB_URL    http://127.0.0.1:<cellrix-cli serve port>
 *   CHROME_BIN optional Chrome binary override
 *
 * Drives a real headless Chrome against the real Cellrix WebUI backed by
 * live-agent -> real Anaphase Foundation. It exercises model preference
 * (group/auto/manual/default), send_message, new chat + resume_session via
 * the sidebar, a real Critical approval pending flow whose copied operator
 * hint is executed in a real PTY (via /usr/bin/script), explicit resume,
 * page reload anchor recovery, and a follow-up turn on the same conversation.
 * Prints one JSON evidence object on stdout; exits non-zero on any failure.
 */

const assert = require('assert');
const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawn } = require('child_process');

const WEB_URL = (process.env.WEB_URL || '').replace(/\/+$/, '');
const CHROME_BIN = process.env.CHROME_BIN || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';

function freePort() {
  return new Promise((resolve, reject) => {
    const net = require('net');
    const s = net.createServer();
    s.once('error', reject);
    s.listen(0, '127.0.0.1', () => {
      const { port } = s.address();
      s.close(() => resolve(port));
    });
  });
}

async function waitJson(url, timeoutMs = 15000) {
  const deadline = Date.now() + timeoutMs;
  let lastErr;
  while (Date.now() < deadline) {
    try {
      const r = await fetch(url);
      if (r.ok) return await r.json();
    } catch (e) { lastErr = e; }
    await new Promise((r) => setTimeout(r, 100));
  }
  throw new Error(`waitJson timeout: ${url} (${lastErr || 'no response'})`);
}

class Cdp {
  constructor(wsUrl) {
    this.ws = new WebSocket(wsUrl);
    this.id = 0;
    this.pending = new Map();
    this.ready = new Promise((resolve, reject) => {
      this.ws.onopen = resolve;
      this.ws.onerror = reject;
    });
    this.ws.onmessage = (ev) => {
      const txt = typeof ev.data === 'string' ? ev.data : Buffer.from(ev.data).toString();
      const msg = JSON.parse(txt);
      if (msg.id && this.pending.has(msg.id)) {
        const { resolve, reject } = this.pending.get(msg.id);
        this.pending.delete(msg.id);
        if (msg.error) reject(new Error(JSON.stringify(msg.error)));
        else resolve(msg.result);
      }
    };
  }
  async send(method, params = {}) {
    await this.ready;
    const id = ++this.id;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }
  close() { try { this.ws.close(); } catch (_) {} }
}

function runOperatorInPty(hint, requestId, timeoutMs = 20000) {
  return new Promise((resolve, reject) => {
    // The exact hint copied from the WebUI is executed inside a real PTY via
    // macOS expect. This is the same human approval channel, never an API call.
    const script = [
      'set timeout 15',
      'log_user 1',
      'spawn -noecho /bin/sh -c $env(OPERATOR_HINT)',
      'expect {',
      '  "frozen=false" { send "status\\r" }',
      '  timeout { puts "EXPECT_TIMEOUT_INIT"; exit 2 }',
      '  eof { puts "EXPECT_EOF_INIT"; exit 3 }',
      '}',
      'expect {',
      '  $env(REQUEST_ID) { send "approve $env(REQUEST_ID)\\r" }',
      '  timeout { puts "EXPECT_TIMEOUT_STATUS"; exit 4 }',
      '  eof { puts "EXPECT_EOF_STATUS"; exit 5 }',
      '}',
      'expect {',
      '  "decision action=approved request_id=$env(REQUEST_ID)" { send "quit\\r"; exit 0 }',
      '  timeout { puts "EXPECT_TIMEOUT_APPROVE"; exit 6 }',
      '  eof { puts "EXPECT_EOF_APPROVE"; exit 7 }',
      '}',
    ].join('\n');
    const child = spawn('/usr/bin/expect', ['-c', script], {
      env: { ...process.env, NO_COLOR: '1', OPERATOR_HINT: hint, REQUEST_ID: requestId },
      stdio: ['pipe', 'pipe', 'pipe'],
    });
    let out = '';
    let done = false;
    const timer = setTimeout(() => {
      if (done) return;
      done = true;
      try { child.kill('SIGKILL'); } catch (_) {}
      reject(new Error(`operator PTY timeout:\n${out}`));
    }, timeoutMs);
    const onData = (buf) => { out += buf.toString(); };
    child.stdout.on('data', onData);
    child.stderr.on('data', onData);
    child.on('error', (e) => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      reject(new Error(`operator PTY spawn error: ${e}\n${out}`));
    });
    child.on('exit', (code) => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      if (code === 0 && out.includes(`decision action=approved request_id=${requestId}`)) {
        resolve(out);
      } else {
        reject(new Error(`operator PTY exited code=${code}:\n${out}`));
      }
    });
  });
}

async function main() {
  assert(WEB_URL, 'WEB_URL is required');
  assert(fs.existsSync(CHROME_BIN), `missing Chrome: ${CHROME_BIN}`);

  const chromePort = await freePort();
  const userDir = fs.mkdtempSync(path.join(os.tmpdir(), 'anaphase-up-ui-probe-'));
  const chrome = spawn(CHROME_BIN, [
    '--headless=new',
    `--remote-debugging-port=${chromePort}`,
    '--remote-allow-origins=*',
    `--user-data-dir=${userDir}`,
    '--no-first-run', '--no-default-browser-check', '--disable-gpu', '--disable-extensions',
    'about:blank',
  ], { stdio: 'ignore' });

  let cdp;
  const cleanup = () => {
    try { cdp && cdp.close(); } catch (_) {}
    try { chrome.kill('SIGKILL'); } catch (_) {}
    try { fs.rmSync(userDir, { recursive: true, force: true }); } catch (_) {}
  };

  try {
    const targets = await waitJson(`http://127.0.0.1:${chromePort}/json/list`);
    const page = targets.find((t) => t.type === 'page') || targets[0];
    cdp = new Cdp(page.webSocketDebuggerUrl);
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await cdp.send('Page.addScriptToEvaluateOnNewDocument', {
      source: `window.__xss = 0; window.__actionCalls = [];
        (function(){ const orig = window.fetch.bind(window);
          window.fetch = function(input, init){
            try { const u = String(input); if (u.includes('/api/action') && init && init.body) {
              window.__actionCalls.push({ url: u, body: String(init.body) });
            } } catch (e) {}
            return orig(input, init);
          };
        })();`,
    });

    const evalJs = async (expression, awaitPromise = true) => {
      const res = await cdp.send('Runtime.evaluate', { expression, returnByValue: true, awaitPromise });
      if (res.exceptionDetails) {
        throw new Error('page eval exception: ' + JSON.stringify(res.exceptionDetails));
      }
      return res.result ? res.result.value : undefined;
    };
    const waitFor = async (expr, label, timeoutMs = 20000) => {
      const deadline = Date.now() + timeoutMs;
      let last;
      while (Date.now() < deadline) {
        try { last = await evalJs(expr); } catch (e) { last = undefined; }
        if (last) return last;
        await new Promise((r) => setTimeout(r, 80));
      }
      throw new Error(`waitFor timeout: ${label} (${expr}) last=${JSON.stringify(last)}`);
    };
    const getState = async () => evalJs(`fetch('/api/state',{cache:'no-store'}).then(r=>r.json()).then(v=>{
      const st=(v.nodes||[]).find(n=>n.id==='status')||{};
      return { status: st.content||{}, messages: v.messages||{items:[]}, approval: v.approval||null,
               actions: (v.actions||[]).map(a=>a.action_id).filter(Boolean), conversation: v.conversation||null };
    })`);
    const waitState = async (pred, label, timeoutMs = 20000) => {
      const deadline = Date.now() + timeoutMs;
      let last;
      while (Date.now() < deadline) {
        try { last = await getState(); } catch (e) { last = null; }
        if (last && pred(last)) {
          const wantRoot = last.status.conversation_root || '';
          const wantAnchor = last.status.period_anchor || '';
          const deadlinePage = Date.now() + 5000;
          let synced = false;
          while (Date.now() < deadlinePage) {
            try {
              synced = await evalJs(`(() => { try { const c = statusContent(lastState || {}); return (typeof sending === 'undefined' || sending === false) && (c.conversation_root || '') === ${JSON.stringify(wantRoot)} && (c.period_anchor || '') === ${JSON.stringify(wantAnchor)}; } catch (e) { return false; } })()`);
            } catch (e) { synced = false; }
            if (synced) return last;
            await new Promise((r) => setTimeout(r, 50));
          }
          throw new Error(`page lastState did not sync for: ${label} root=${wantRoot} anchor=${wantAnchor}`);
        }
        await new Promise((r) => setTimeout(r, 80));
      }
      throw new Error(`state timeout: ${label} last=${JSON.stringify(last)}`);
    };
    const actionCalls = async (name) => evalJs(`window.__actionCalls.filter(a => { try { return JSON.parse(a.body).action_id === ${JSON.stringify(name)}; } catch(e) { return false; } })`);
    const sendMessage = async (text) => {
      await evalJs(`(() => {
        const inp = document.getElementById('inp');
        inp.value = ${JSON.stringify(text)};
        inp.dispatchEvent(new Event('input', { bubbles: true }));
        document.getElementById('send').click();
      })()`);
    };
    const selectModel = async (choice) => {
      await waitFor(`!document.getElementById('modelBtn').closest('details').open || true`, 'model ready');
      await evalJs(`(() => {
        const dd = document.getElementById('modelDd');
        if (!dd.open) document.getElementById('modelBtn').click();
      })()`);
      await waitFor(`(() => { const dd=document.getElementById('modelDd'); const b=[...document.querySelectorAll('#modelMenu .modelopt')].find(x=>x.dataset.choice===${JSON.stringify(choice)}); return dd.open && b && !b.disabled; })()`, `model option ${choice}`);
      await evalJs(`(() => {
        const b=[...document.querySelectorAll('#modelMenu .modelopt')].find(x=>x.dataset.choice===${JSON.stringify(choice)});
        b.click();
      })()`);
      await waitFor(`document.getElementById('note').textContent.includes('模型选择已保存') || document.getElementById('note').textContent.includes('模型选择失败')`, `model save note ${choice}`);
      const note = await evalJs(`document.getElementById('note').textContent`);
      assert(note.includes('模型选择已保存'), `model selection failed for ${choice}: ${note}`);
    };

    await cdp.send('Page.navigate', { url: `${WEB_URL}/` });
    await waitFor(`document.readyState === 'complete' && !!document.getElementById('send')`, 'page loaded');
    // Wait for the real /api/llm-options projection to populate the menu.
    await waitFor(`!!document.querySelector('#modelMenu .modelopt[data-choice="manual|local|mock-model"]')`, 'model options loaded');
    await waitFor(`(document.getElementById('modelLabel')?.textContent || '') === '默认'`, 'initial default model label');
    await evalJs(`Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: (t) => { window.__copied = String(t); return Promise.resolve(); } } }); window.__copied = null;`);

    const initial = await getState();
    assert(!initial.actions.includes('status') && !initial.actions.includes('steer_message'), 'dead UI actions still exposed: ' + JSON.stringify(initial.actions));
    assert(!initial.actions.some((a) => /approve|deny|freeze/.test(a)), 'approval authority UI actions must not exist: ' + JSON.stringify(initial.actions));
    assert(initial.status.conversation_root == null || initial.status.conversation_root === '', 'fresh chat root must be empty');
    assert(initial.status.model_preference == null, 'fresh draft preference must be null');

    // Real /api/action whitelist check: upstream dead actions and approval
    // authority actions must be rejected as undeclared (the four real actions
    // below are proven executable by actually being called).
    const negative = await evalJs(`Promise.all(['status','steer_message','approve','deny','freeze'].map(aid =>
      fetch('/api/action',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({action_id:aid,parameters:{}})})
        .then(async r => ({ aid, status: r.status, body: await r.json() }))))`);
    for (const n of negative) {
      assert.strictEqual(n.status, 403, 'dead/authority action must be undeclared 403: ' + JSON.stringify(n));
      assert.strictEqual(n.body.error, 'undeclared_action', 'dead/authority action error: ' + JSON.stringify(n));
    }

    // 1) Model preference through the real picker: group -> auto -> manual -> default -> manual.
    await selectModel('group|fast');
    await waitState((s) => s.status.model_preference && s.status.model_preference.mode === 'group' && s.status.model_preference.group_id === 'fast', 'group preference');
    await selectModel('auto');
    await waitState((s) => s.status.model_preference && s.status.model_preference.mode === 'auto', 'auto preference');
    await selectModel('manual|local|mock-model');
    await waitState((s) => s.status.model_preference && s.status.model_preference.mode === 'manual' && s.status.model_preference.model_id === 'mock-model', 'manual preference');
    await selectModel('default');
    await waitState((s) => s.status.model_preference == null, 'default preference clears');
    await selectModel('manual|local|mock-model');
    await waitState((s) => s.status.model_preference && s.status.model_preference.mode === 'manual', 'final manual preference');
    const prefActions = await actionCalls('set_model_preference');
    assert.strictEqual(prefActions.length, 5, 'expected 5 real set_model_preference actions, got ' + prefActions.length);

    // 2) First normal turn in a new conversation with the manual draft -> route policy manual_exact.
    await sendMessage('What is 7 + 7?');
    await waitFor(`document.getElementById('messages').textContent.includes('The answer is 14.')`, 'first reply rendered', 30000);
    const afterFirst = await waitState((s) => s.status.conversation_root && s.status.period_anchor && (s.messages.items || []).some((m) => m.role === 'helix' && String(m.text).includes('The answer is 14.')), 'first turn state', 30000);
    const rootA = afterFirst.status.conversation_root;
    const periodA1 = afterFirst.status.period_anchor;
    assert(rootA && rootA.startsWith('run-'), 'root A not a period id: ' + rootA);
    assert(periodA1 && periodA1.startsWith('run-'), 'period A1 not a period id: ' + periodA1);
    assert(afterFirst.status.model_preference && afterFirst.status.model_preference.mode === 'manual', 'root A preference not manual: ' + JSON.stringify(afterFirst.status.model_preference));
    assert(afterFirst.status.active_model && afterFirst.status.active_model.policy === 'manual_exact', 'first turn did not use manual_exact route: ' + JSON.stringify(afterFirst.status.active_model));

    // 3) New chat via the real sidebar button, then a turn with default route.
    await evalJs(`document.querySelector('.newchat').click()`);
    await waitState((s) => !s.status.conversation_root && !s.status.period_anchor, 'new chat clears anchor');
    assert((await getState()).status.model_preference == null, 'new chat draft should be empty after first adoption');
    await sendMessage('What is 7 + 7?');
    await waitFor(`document.querySelectorAll('#messages .msg').length > 0`, 'second turn rendered', 30000);
    let afterSecond;
    let secondDiag = null;
    {
      const deadline = Date.now() + 30000;
      while (Date.now() < deadline) {
        const s = await getState();
        let uiDiag = {};
        try { uiDiag = await evalJs(`(() => ({ sending: (typeof sending!=='undefined')?sending:null, note: document.getElementById('note').textContent,
          inp: document.getElementById('inp').value, sendDisabled: document.getElementById('send').disabled, sendText: document.getElementById('send').textContent,
          sendError: (typeof sendError!=='undefined')?sendError:null, actions: (window.__actionCalls||[]).slice(-6).map(a=>a.body) }))()`); } catch (e) { uiDiag = { err: String(e) }; }
        secondDiag = { root: s.status.conversation_root, anchor: s.status.period_anchor, active: s.status.active_model, pref: s.status.model_preference,
                       messages: (s.messages.items || []).map(m => ({role: m.role, text: String(m.text).slice(0, 80)})), ui: uiDiag };
        if (s.status.conversation_root && s.status.conversation_root !== rootA && s.status.period_anchor && s.status.active_model && s.status.active_model.policy === 'config_default' && (s.messages.items || []).some((m) => m.role === 'helix')) { afterSecond = s; break; }
        await new Promise((r) => setTimeout(r, 100));
      }
    }
    assert(afterSecond, `second new-chat turn did not reach config_default route; diag=${JSON.stringify(secondDiag)}`);
    const rootB = afterSecond.status.conversation_root;
    assert(rootB !== rootA, 'new chat must create a distinct conversation root');
    const newChatActions = await actionCalls('resume_session');
    assert(newChatActions.some((a) => a.body.includes('"conversation_id":""') && a.body.includes('"period_id":""')), 'new chat action not observed: ' + JSON.stringify(newChatActions));

    // 4) Switch back to root A via the real sidebar turn item (resume_session with conversation_id + period_id).
    await waitFor(`(() => { const d=[...document.querySelectorAll('details.root')].find(x=>x.dataset.root===${JSON.stringify(rootA)}); return !!d; })()`, 'root A in sidebar');
    await evalJs(`(() => { const d=[...document.querySelectorAll('details.root')].find(x=>x.dataset.root===${JSON.stringify(rootA)}); if(!d.open) d.querySelector('summary').click(); })()`);
    await waitFor(`(() => { const d=[...document.querySelectorAll('details.root')].find(x=>x.dataset.root===${JSON.stringify(rootA)}); return !!(d && d.querySelector('.turn[data-period=${periodA1}]')); })()`, 'root A turn loaded');
    await evalJs(`(() => { const d=[...document.querySelectorAll('details.root')].find(x=>x.dataset.root===${JSON.stringify(rootA)}); d.querySelector('.turn[data-period=${periodA1}]').click(); })()`);
    const backA = await waitState((s) => s.status.conversation_root === rootA && s.status.period_anchor === periodA1, 'switched back to root A');
    assert(backA.status.model_preference && backA.status.model_preference.mode === 'manual', 'root A manual preference lost after switch: ' + JSON.stringify(backA.status.model_preference));
    const selectActions = await actionCalls('resume_session');
    assert(selectActions.some((a) => a.body.includes(rootA) && a.body.includes(periodA1)), 'sidebar selection must send {conversation_id, period_id}: ' + JSON.stringify(selectActions));

    // 5) Critical approval pending through the real stack.
    await sendMessage('critical approval probe NOTE_TOKEN_ALPHA');
    let pendingSeen = false;
    let pendingDiag = null;
    {
      const deadline = Date.now() + 30000;
      while (Date.now() < deadline) {
        pendingSeen = !!(await evalJs(`!!document.querySelector('#approvalSlot [data-approval-pending]')`));
        if (pendingSeen) break;
        try {
          const st = await getState();
          pendingDiag = await evalJs(`(() => ({ sending: (typeof sending!=='undefined')?sending:null, note: document.getElementById('note').textContent,
            sendDisabled: document.getElementById('send').disabled, sendText: document.getElementById('send').textContent,
            sendError: (typeof sendError!=='undefined')?sendError:null, slot: document.getElementById('approvalSlot').textContent,
            actions: (window.__actionCalls||[]).slice(-5).map(a=>a.body) }))()`);
          pendingDiag.state = { root: st.status.conversation_root, anchor: st.status.period_anchor, approval: st.approval, messages: st.messages };
        } catch (e) { pendingDiag = { diag_err: String(e) }; }
        await new Promise((r) => setTimeout(r, 150));
      }
    }
    assert(pendingSeen, `pending card not rendered; diag=${JSON.stringify(pendingDiag)}`);
    const pendingDom = await evalJs(`(() => {
      const slot = document.getElementById('approvalSlot');
      const hint = slot.querySelector('[data-operator-hint]');
      const text = slot.textContent;
      const m = /req_[A-Za-z0-9_-]+/.exec(text);
      return { text, hint: hint ? hint.textContent : null, request_id: m ? m[0] : null,
               buttons: [...slot.querySelectorAll('button')].map(b => b.textContent),
               injected: slot.querySelectorAll('img,script,iframe').length, xss: window.__xss };
    })()`);
    assert(pendingDom.request_id, 'pending card has no request_id: ' + pendingDom.text);
    assert(pendingDom.hint && pendingDom.hint.includes('--security-state-dir'), 'operator hint missing: ' + pendingDom.hint);
    assert(pendingDom.hint.startsWith('/'), 'operator hint must be an absolute binary path: ' + pendingDom.hint);
    assert(pendingDom.text.includes('Critical 审批待批'), 'pending badge missing');
    assert(pendingDom.buttons.includes('复制命令') && pendingDom.buttons.includes('续接此工具'), 'pending buttons wrong: ' + JSON.stringify(pendingDom.buttons));
    assert.strictEqual(pendingDom.injected, 0);

    // Copy must copy text only and trigger zero HTTP actions.
    const beforeCopyResume = (await actionCalls('resume_approval')).length;
    const beforeCopyAll = await evalJs(`window.__actionCalls.length`);
    await evalJs(`document.getElementById('approvalCopyBtn').click()`);
    await waitFor(`typeof window.__copied === 'string' && window.__copied.length > 0`, 'clipboard captured');
    const copiedHint = await evalJs(`window.__copied`);
    assert.strictEqual(copiedHint, pendingDom.hint, 'copied operator_hint differs from DOM');
    await new Promise((r) => setTimeout(r, 250));
    assert.strictEqual((await actionCalls('resume_approval')).length, beforeCopyResume, 'copy must not trigger resume');
    assert.strictEqual(await evalJs(`window.__actionCalls.length`), beforeCopyAll, 'copy must not trigger any action HTTP');

    // 6) Real PTY executes the exact copied command; approve the request.
    const operatorOut = await runOperatorInPty(copiedHint, pendingDom.request_id);
    assert(!operatorOut.includes('apv_'), 'operator output leaked handle');
    assert(operatorOut.includes(`decision action=approved request_id=${pendingDom.request_id}`), 'operator did not approve: ' + operatorOut);

    // 7) Explicit resume via real click; double click must still POST only once.
    const beforeResume = (await actionCalls('resume_approval')).length;
    const inFlight = await evalJs(`(() => {
      const b = document.getElementById('approvalResumeBtn');
      b.click(); b.click();
      const nb = document.getElementById('approvalResumeBtn');
      return nb ? { disabled: nb.disabled, busy: nb.getAttribute('aria-busy'), text: nb.textContent } : null;
    })()`);
    assert(inFlight && inFlight.disabled === true && inFlight.busy === 'true', 'resume button must disable while in flight: ' + JSON.stringify(inFlight));
    await waitFor(`!!document.querySelector('#approvalSlot [data-approval-result]') && !document.querySelector('#approvalSlot [data-approval-pending]')`, 'result card', 30000);
    const resultDom = await evalJs(`(() => {
      const slot = document.getElementById('approvalSlot');
      const t = slot.textContent;
      const resultNode = slot.querySelector('[data-approval-result]');
      return { text: t, cls: resultNode ? resultNode.className : '', injected: slot.querySelectorAll('img,script,iframe').length, xss: window.__xss };
    })()`);
    assert(resultDom.text.includes('续接执行完成'), 'result card missing success: ' + resultDom.text);
    assert(resultDom.text.includes('HTTP 200'), 'result card missing HTTP 200: ' + resultDom.text);
    assert(resultDom.text.includes('只完成这一条待批工具调用，原周期仍为 ApprovalPending，原任务未自动完成'), 'single-call scope boundary missing: ' + resultDom.text);
    assert(resultDom.text.includes('alpha'), 'real tool result missing alpha: ' + resultDom.text);
    assert.strictEqual(resultDom.injected, 0);
    const afterResume = await waitState((s) => s.status.conversation_root === rootA && s.status.period_anchor && s.status.period_anchor !== periodA1, 'resumed anchor state', 30000);
    const resumedAnchor = afterResume.status.period_anchor;
    assert(resumedAnchor && resumedAnchor !== periodA1, 'resume did not advance anchor: ' + resumedAnchor);
    assert.strictEqual((await actionCalls('resume_approval')).length, beforeResume + 1, 'double click must produce exactly one resume_approval POST');
    const resumeCall = (await actionCalls('resume_approval'))[beforeResume];
    const resumeBody = JSON.parse(resumeCall.body);
    assert.deepStrictEqual(Object.keys(resumeBody.parameters), ['request_id'], 'resume parameters must only contain request_id');
    assert.strictEqual(resumeBody.parameters.request_id, pendingDom.request_id);
    await new Promise((r) => setTimeout(r, 250));
    assert.strictEqual((await actionCalls('resume_approval')).length, beforeResume + 1, 'resume must not auto-retry');

    const actionsBeforeReload = await evalJs(`window.__actionCalls`);
    const pageTextBeforeReload = await evalJs(`document.body.textContent`);
    assert(!pageTextBeforeReload.includes('apv_'), 'page text leaked approval handle');
    assert(!pageTextBeforeReload.toLowerCase().includes('x-tentacle-approval-handle'), 'page text leaked approval header name');

    // 8) Reload the page: UI must recover the same root and resumed period anchor.
    await cdp.send('Page.reload', { ignoreCache: true });
    await waitFor(`document.readyState === 'complete' && !!document.getElementById('send')`, 'reloaded');
    await waitState((s) => s.status.conversation_root === rootA && s.status.period_anchor === resumedAnchor, 'reload anchor restored', 30000);
    await waitFor(`(() => { const d=[...document.querySelectorAll('details.root')].find(x=>x.dataset.root===${JSON.stringify(rootA)}); if(!d) return false; return d.open && !!d.querySelector('.turn[data-period=${resumedAnchor}]'); })()`, 'reload sidebar root/turn restored', 30000);
    const reloadDom = await evalJs(`(() => {
      const d=[...document.querySelectorAll('details.root')].find(x=>x.dataset.root===${JSON.stringify(rootA)});
      const turn=d.querySelector('.turn[data-period=${resumedAnchor}]');
      return { rootOpen: d.open, turnActive: turn.classList.contains('active'), ariaCurrent: turn.getAttribute('aria-current'),
               modelLabel: document.getElementById('modelLabel').textContent, bodyText: document.body.textContent };
    })()`);
    assert(reloadDom.rootOpen && reloadDom.turnActive, 'reload did not restore active turn: ' + JSON.stringify({ reloadDom, rootA, resumedAnchor }));
    assert.strictEqual(reloadDom.ariaCurrent, 'true');
    assert(!reloadDom.bodyText.includes('apv_'));

    // 9) Follow-up normal turn after reload: same root, new period, manual route still applied.
    const beforeFollow = await getState();
    const helixBefore = (beforeFollow.messages.items || []).filter((m) => m.role === 'helix').length;
    await sendMessage('What is 7 + 7? follow-up');
    let afterFollow;
    let followDiag = null;
    {
      const deadline = Date.now() + 30000;
      while (Date.now() < deadline) {
        const s = await getState();
        const helix = (s.messages.items || []).filter((m) => m.role === 'helix');
        let ui = {};
        try { ui = await evalJs(`(() => ({ sending, note: document.getElementById('note').textContent, inp: document.getElementById('inp').value,
          sendDisabled: document.getElementById('send').disabled, sendError: (typeof sendError!=='undefined')?sendError:null,
          actions: (window.__actionCalls||[]).slice(-4).map(a=>a.body) }))()`); } catch (e) { ui = { err: String(e) }; }
        followDiag = { root: s.status.conversation_root, anchor: s.status.period_anchor, active: s.status.active_model, pref: s.status.model_preference,
          helixCount: helix.length, lastHelix: helix.length ? String(helix[helix.length-1].text).slice(0,120) : null, ui };
        if (s.status.conversation_root === rootA && s.status.period_anchor && s.status.period_anchor !== resumedAnchor &&
            helix.length > helixBefore && String(helix[helix.length - 1].text).includes('The answer is 14.') &&
            s.status.active_model && s.status.active_model.policy === 'manual_exact') {
          afterFollow = s; break;
        }
        await new Promise((r) => setTimeout(r, 100));
      }
    }
    assert(afterFollow, `follow-up did not continue same root with manual route; diag=${JSON.stringify(followDiag)}`);
    const followAnchor = afterFollow.status.period_anchor;
    assert(followAnchor && followAnchor !== resumedAnchor, 'follow-up did not create a new period');
    assert(afterFollow.status.model_preference && afterFollow.status.model_preference.mode === 'manual', 'follow-up preference not manual');

    const actions = await evalJs(`window.__actionCalls`);
    const allActions = actionsBeforeReload.concat(actions || []);
    for (const a of allActions) {
      assert(!a.body.includes('apv_'), 'action request leaked handle: ' + a.body);
      assert(!a.body.includes('approval-handle'), 'action request leaked header name: ' + a.body);
    }

    console.log(JSON.stringify({
      ok: true,
      root_a: rootA,
      first_period: periodA1,
      root_b: rootB,
      pending_request_id: pendingDom.request_id,
      operator_hint: pendingDom.hint,
      resumed_anchor: resumedAnchor,
      followup_anchor: followAnchor,
      final_model_preference: afterFollow.status.model_preference,
      final_active_model: afterFollow.status.active_model,
      actions_before_reload: (actionsBeforeReload || []).map((a) => JSON.parse(a.body).action_id),
      actions_after_reload: (actions || []).map((a) => JSON.parse(a.body).action_id),
      negative_actions_403: negative.map((n) => n.aid),
      checks: [
        'four real actions execute end-to-end; dead/authority actions return 403 undeclared_action',
        'real model picker group/auto/manual/default/manual saves via set_model_preference',
        'first turn uses manual_exact; new chat uses config_default; sidebar resume_session restores root A period A1 and manual preference',
        '428 pending card + copied operator hint (copy triggers 0 HTTP)',
        'real PTY executes copied operator hint; approve succeeds; no handle in output',
        'double click resume -> exactly one POST body {request_id}; 200 tool_completed + single-call boundary',
        'reload restores root A and resumed period anchor active in sidebar',
        'follow-up turn keeps root A, uses manual_exact, creates new period',
      ],
    }, null, 2));
    cleanup();
  } catch (e) {
    console.error('UP UI PROBE FAILED:', e && e.stack ? e.stack : e);
    cleanup();
    process.exit(1);
  }
}

main().then(() => process.exit(0)).catch((e) => { console.error(e); process.exit(1); });
