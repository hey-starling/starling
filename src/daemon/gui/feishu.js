"use strict";

const feishuStatuses = {
  disconnected: "尚未连接飞书",
  starting: "正在向飞书申请二维码…",
  waiting: "等待扫码确认",
  testing: "正在发送测试卡…",
  bound: "绑定已保存，请发送测试卡并确认本人收到",
  test_sent: "等待本人确认收到测试卡",
  ready: "通知就绪",
  failed: "连接或测试失败，可重试",
  expired: "二维码已过期",
  denied: "已拒绝创建或授权",
  cancelled: "本次连接已取消",
  unsupported_region: "仅支持大陆飞书",
  callback_test_sent: "请在飞书点击跳转测试卡",
};

const feishuStatusesEn = {
  disconnected: "Feishu is not connected yet",
  starting: "Requesting QR code from Feishu…",
  waiting: "Waiting for QR scan confirmation",
  testing: "Sending test card…",
  bound: "Binding saved. Send a test card and confirm you received it",
  test_sent: "Waiting for your confirmation of the test card",
  ready: "Notifications ready",
  failed: "Connection or test failed. Please retry",
  expired: "QR code expired",
  denied: "Creation or authorization declined",
  cancelled: "Connection cancelled",
  unsupported_region: "Only Mainland China Feishu is supported",
  callback_test_sent: "Click the jump test card in Feishu",
};

function feishuViewState(view) {
  const isEn = Boolean(globalThis.peerlyI18n?.isEn());
  const statuses = isEn ? feishuStatusesEn : feishuStatuses;
  const busy = ["starting", "waiting", "testing", "callback_test_sent"].includes(view.state);
  const needsConfirmation = view.state === "test_sent" && !view.ready;
  const retest = view.state === "test_sent" && view.ready;
  const label = view.state === "ready" && view.callback_ready
    ? (isEn ? "Notifications and click-to-open ready" : "通知和单击跳转就绪")
    : statuses[view.state] || (isEn ? "Please reconnect" : "请重新连接");
  const message = view.message ? (isEn ? ". " : "。") + view.message : "";
  const stillReady = view.ready && view.state !== "ready"
    ? (isEn ? ". Previously bound notifications remain enabled." : "。原绑定的通知仍已启用。")
    : "";
  return {
    status: retest
      ? (isEn
          ? "Test card sent. Check Feishu for the test card. Previously bound notifications remain enabled."
          : "测试卡已发送。请在飞书查看测试卡。原绑定的通知仍已启用。")
      : label + message + stillReady,
    busy,
    canEnableClick: view.ready && view.callback_supported && !view.callback_ready && !busy,
    needsConfirmation,
  };
}

function createFeishuClient({ request, authenticate, getCsrf, onView, onBusy }) {
  let id = null;
  let acting = false;
  let revision = 0;

  async function send(action, recovered = false) {
    const response = await request("/feishu", {
      method: "POST",
      headers: { "Content-Type": "application/json", "X-CSRF-Token": getCsrf() },
      body: JSON.stringify({ action, id }),
    });
    if (response.status === 403 && !recovered) {
      await response.body?.cancel().catch(() => {});
      await authenticate();
      return send(action, true);
    }
    if (!response.ok) throw Error(await response.text());
    return response.json();
  }

  function publish(view) {
    id = view.id;
    onView(view);
  }

  async function refresh() {
    if (acting) return;
    const requested = ++revision;
    try {
      const view = await send("status");
      if (requested === revision) publish(view);
    } catch (error) {
      if (requested === revision) throw error;
    }
  }

  async function act(action) {
    if (acting) return;
    // The action supersedes every status request issued before the click.
    ++revision;
    acting = true;
    try {
      onBusy(true);
      publish(await send(action));
    } finally {
      acting = false;
      onBusy(false);
    }
  }

  return { refresh, act };
}
