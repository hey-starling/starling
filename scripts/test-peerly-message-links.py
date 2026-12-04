#!/usr/bin/env python3
"""Run the shipping Swift parser/queue with no AppKit, process launch, credentials, or real daemon."""
import pathlib
import subprocess
import tempfile

root = pathlib.Path(__file__).resolve().parents[1]
with tempfile.TemporaryDirectory(prefix="peerly-message-links-") as temp:
    swift_cache = ["-module-cache-path", str(pathlib.Path(temp) / "module-cache")]
    main = pathlib.Path(temp) / "main.swift"
    main.write_text('''import Foundation
let id = "01ARZ3NDEKTSV4RRFFQ69G5FAV"
let good = "starling://messages/" + id
precondition(peerlyMessageID(good) == id)
let invalid = try String(contentsOfFile: CommandLine.arguments[1], encoding: .utf8)
var queue = MessageLinks()
for raw in invalid.split(separator: "\\n") {
    precondition(peerlyMessageID(String(raw)) == nil, String(raw))
    if let parsed = URL(string: String(raw)) { precondition(peerlyMessageID(parsed.absoluteString) == nil, String(raw)) }
    precondition(!queue.accept(String(raw)))
}
precondition(queue.pending.isEmpty)
precondition(queue.accept(good))
precondition(queue.accept(good))
precondition(queue.pending == [id])
var opened: [String] = []
queue.flush { _ in false }
precondition(queue.pending == [id])
queue.flush { opened.append($0); return true }
precondition(opened == [id] && queue.pending.isEmpty)
queue.flush { opened.append($0); return true }
precondition(opened == [id])
precondition(queue.accept(good))
queue.flush { opened.append($0); return true }
precondition(opened == [id, id], "a later human click can navigate again")
print("PASS Swift strict message links, cold-start dedupe, failed-write retention, one drain, warm click")
''')
    binary = pathlib.Path(temp) / "check"
    subprocess.run(["swiftc", "-O", *swift_cache, str(root / "desktop/macos/MessageLinks.swift"), str(main), "-o", str(binary)], check=True)
    subprocess.run([str(binary), str(root / "tests/fixtures/message-links-invalid.txt")], check=True)

    native = pathlib.Path(temp) / "native-check"
    subprocess.run(["swiftc", "-O", *swift_cache, "-D", "PEERLY_MESSAGE_LINK_TEST", "-framework", "AppKit", "-framework", "UserNotifications", "-framework", "WebKit", str(root / "desktop/macos/Peerly.swift"), str(root / "desktop/macos/MessageLinks.swift"), "-o", str(native)], check=True)
    subprocess.run([str(native)], check=True, timeout=20)
