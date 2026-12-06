ObjC.import("Cocoa")
ObjC.import("Foundation")

function run([title, request, question, secs, icon]) {
  const env = $.NSProcessInfo.processInfo.environment
  const langObj = env.objectForKey("PEERLY_LANG")
  const isEn = langObj && !langObj.isNil() && ObjC.unwrap(langObj) === "en"
  const brandObj = env.objectForKey("PEERLY_BRAND")
  const BRAND = brandObj && !brandObj.isNil() && ObjC.unwrap(brandObj) ? ObjC.unwrap(brandObj) : "Starling"
  const L = (zh, en) => (isEn ? en : zh)
  const app = $.NSApplication.sharedApplication
  app.setActivationPolicy($.NSApplicationActivationPolicyAccessory)
  let answer = null
  ObjC.registerSubclass({ name: "ReasonApprovalPanel", superclass: "NSPanel", methods: {
    "canBecomeKeyWindow": { types: ["bool", []], implementation: () => true },
    "canBecomeMainWindow": { types: ["bool", []], implementation: () => false },
  } })
  ObjC.registerSubclass({ name: "Answer", methods: {
    "approve:": { types: ["void", ["id"]], implementation: () => { answer = ["approve", note.stringValue.js]; app.stop(null) } },
    "deny:": { types: ["void", ["id"]], implementation: () => { answer = ["deny", note.stringValue.js]; app.stop(null) } },
    "later:": { types: ["void", ["id"]], implementation: () => app.stop(null) },
  } })
  const target = $.Answer.alloc.init
  const color = hex => $.NSColor.colorWithSRGBRedGreenBlueAlpha(
    parseInt(hex.slice(0, 2), 16) / 255, parseInt(hex.slice(2, 4), 16) / 255,
    parseInt(hex.slice(4, 6), 16) / 255, 1)
  const colors = { background: color("000000"), text: color("e5e5e5"), muted: color("808080"),
    secondary: color("262626"), primary: color("e6e6e6"), primaryText: color("000000") }
  const screen = $.NSScreen.mainScreen
  const available = screen && !screen.isNil() ? screen.visibleFrame.size : { width: 1024, height: 768 }
  const width = Math.min(400, Math.max(280, available.width - 40))
  const textWidth = width - 32
  const [rs, qs] = [Array.from(request), Array.from(question)]
  let [r, q] = [rs.length, qs.length]
  const cut = (s, n) => s.slice(0, n).join("").trimEnd() + (n < s.length ? "…" : "")
  const text = () => (request ? `${cut(rs, r)}\n\n${L("你的 Agent 询问：", "Your agent asks:")}` : "") + cut(qs, q)
  const label = $.NSTextField.wrappingLabelWithString(text())
  label.font = $.NSFont.systemFontOfSize(13)
  label.textColor = color("d4d4d4")
  label.selectable = true
  const tall = () => label.cell.cellSizeForBounds($.NSMakeRect(0, 0, textWidth, 1e7)).height
  const maxBody = Math.max(48, Math.min(320, available.height - 224))
  // The returned counts describe this exact text; shorten the question before the teammate's request.
  while (tall() > maxBody && r + q > 0) {
    if (q > 0) q = Math.max(0, q - 20); else r = Math.max(0, r - 20)
    label.stringValue = text()
  }
  const h = Math.max(tall(), 48)
  const height = h + 184
  const panel = $.ReasonApprovalPanel.alloc.initWithContentRectStyleMaskBackingDefer(
    $.NSMakeRect(0, 0, width, height), 128, 2, false)
  panel.title = title
  panel.level = 8
  panel.opaque = false
  panel.backgroundColor = $.NSColor.clearColor
  panel.hasShadow = true
  panel.releasedWhenClosed = false
  panel.movableByWindowBackground = true
  panel.becomesKeyOnlyIfNeeded = true
  panel.collectionBehavior = 1 | 256
  panel.appearance = $.NSAppearance.appearanceNamed($.NSAppearanceNameDarkAqua)
  const background = $.NSBox.alloc.initWithFrame($.NSMakeRect(0, 0, width, height))
  background.boxType = 4
  background.titlePosition = 0
  background.borderWidth = 0
  background.borderType = 0
  background.cornerRadius = 18
  background.fillColor = colors.background
  background.contentViewMargins = $.NSMakeSize(0, 0)
  const content = $.NSView.alloc.initWithFrame($.NSMakeRect(0, 0, width, height))
  background.contentView = content
  panel.contentView = background
  const put = (view, x, y, w, vh) => { view.frame = $.NSMakeRect(x, y, w, vh); content.addSubview(view) }
  const brand = $.NSTextField.labelWithString(L(`${BRAND} · 待你确认`, `${BRAND} · Action Required`))
  brand.font = $.NSFont.systemFontOfSize(11)
  brand.textColor = colors.muted
  const image = icon && $.NSImage.alloc.initWithContentsOfFile(icon)
  const hasIcon = image && !image.isNil()
  if (hasIcon) put($.NSImageView.imageViewWithImage(image), 16, h + 153, 20, 20)
  put(brand, hasIcon ? 44 : 16, h + 155, textWidth - (hasIcon ? 28 : 0), 18)
  const heading = $.NSTextField.labelWithString(title)
  heading.font = $.NSFont.systemFontOfSizeWeight(13, $.NSFontWeightMedium)
  heading.textColor = colors.text
  heading.cell.lineBreakMode = 5
  heading.toolTip = title
  put(heading, 16, h + 126, textWidth, 22)
  put(label, 16, 116, textWidth, h)
  const noteLabel = $.NSTextField.labelWithString(L("备注（可选）", "Note (optional)"))
  noteLabel.font = $.NSFont.systemFontOfSize(11)
  noteLabel.textColor = colors.muted
  put(noteLabel, 16, 89, textWidth, 18)
  const note = $.NSTextField.alloc.init
  note.font = $.NSFont.systemFontOfSize(13)
  note.textColor = colors.text
  note.backgroundColor = colors.secondary
  note.placeholderString = L("补充你的决定或说明", "Add a note for your decision")
  note.accessibilityLabel = L("备注，可选", "Note, optional")
  note.target = target
  note.action = "approve:"
  put(note, 16, 53, textWidth, 28)
  panel.initialFirstResponder = note
  const button = (name, x, w, action, key, primary, enabled = true) => {
    const b = $.NSButton.buttonWithTitleTargetAction(name, target, action)
    const foreground = enabled ? primary ? colors.primaryText : colors.text : colors.muted
    const font = $.NSFont.systemFontOfSize(13)
    b.font = font
    b.enabled = enabled
    // Keep native button actions and focus, while drawing the same flat surface as the island.
    const surface = $.NSBox.alloc.initWithFrame($.NSMakeRect(x, 12, w, 34))
    surface.boxType = 4
    surface.titlePosition = 0
    surface.borderWidth = 0
    surface.borderType = 0
    surface.cornerRadius = 9
    surface.fillColor = enabled && primary ? colors.primary : colors.secondary
    content.addSubview(surface)
    b.bordered = false
    b.appearance = $.NSAppearance.appearanceNamed(enabled && primary ? $.NSAppearanceNameAqua : $.NSAppearanceNameDarkAqua)
    b.cell.highlightsBy = 2
    b.contentTintColor = foreground
    b.keyEquivalent = key
    put(b, x, 12, w, 34)
  }
  const laterWidth = isEn ? 84 : 72
  const buttonWidth = Math.min(112, (textWidth - laterWidth - 16) / 2)
  button(L("不回答", "Not now"), 16, laterWidth, "later:", "", false)
  button(L("拒绝", "Deny"), width - 24 - 2 * buttonWidth, buttonWidth, "deny:", "\u001b", false)
  button(L("批准", "Approve"), width - 16 - buttonWidth, buttonWidth, "approve:", "\r", true)
  panel.center
  // A floating decision must not turn a Return typed in another application into approval.
  panel.orderFrontRegardless
  $.NSTimer.scheduledTimerWithTimeIntervalTargetSelectorUserInfoRepeats(Number(secs), app, "stop:", null, false)
  app.run
  return answer ? `${answer[0]}\n${r}\n${q}\n${answer[1]}` : ""
}
