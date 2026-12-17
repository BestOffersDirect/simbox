import Foundation
import SwiftUI

@main
struct SimboxProbe: App {
    @Environment(\.scenePhase) private var phase
    @State private var status = "Waiting for a challenge"
    @State private var passed = false

    var body: some Scene {
        WindowGroup {
            #if targetEnvironment(simulator)
            RevisionView()
            #else
            VStack(spacing: 16) {
                Image(systemName: passed ? "checkmark.circle.fill" : "iphone")
                    .font(.system(size: 56))
                    .foregroundStyle(passed ? Color.green : Color.blue)
                Text("Simbox Probe").font(.title.bold())
                Text(status).accessibilityIdentifier("probe.status")
            }
            .padding()
            .task(id: phase) {
                guard phase == .active, !passed else { return }
                await check()
            }
            #endif
        }
    }

    @MainActor
    private func check() async {
        guard let bundle = Bundle.main.bundleIdentifier,
              let build = Bundle.main.infoDictionary?["CFBundleVersion"] as? String,
              let documents = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask).first
        else { status = "Missing app metadata"; return }

        let automatic = ProcessInfo.processInfo.environment["SIMBOX_CHALLENGE"]
        let request = documents.appendingPathComponent("SimboxChallenge")
        let answer = documents.appendingPathComponent("SimboxReady")
        for _ in 0..<180 {
            if Task.isCancelled { return }
            let token = automatic ?? (try? String(contentsOf: request, encoding: .utf8))
            if let token, token.utf8.count == 48,
               token.allSatisfy({ $0.isHexDigit }) {
                let line = "SIMBOX_READY \(token) \(bundle) \(build)"
                do {
                    // Exercise a write/read round trip in this new app's sandbox.
                    let data = Data(line.utf8)
                    let probe = FileManager.default.temporaryDirectory.appendingPathComponent("roundtrip")
                    try data.write(to: probe, options: .atomic)
                    guard try Data(contentsOf: probe) == data else {
                        status = "Storage check failed"
                        return
                    }
                    if automatic == nil {
                        try data.write(to: answer, options: .atomic)
                    } else {
                        try FileHandle.standardOutput.write(contentsOf: Data((line + "\n").utf8))
                    }
                    status = "Storage check passed · build \(build)"
                    passed = true
                } catch {
                    status = "Could not complete storage or output check"
                }
                return
            }
            try? await Task.sleep(nanoseconds: 500_000_000)
        }
        status = "No challenge received"
    }
}

#if targetEnvironment(simulator)
private struct RevisionView: View {
    private let revision = Bundle.main.infoDictionary?["SimboxRevision"] as? String ?? ""

    var body: some View {
        GeometryReader { frame in
            ZStack {
                Color.black
                Text("Simbox Probe").offset(y: -frame.size.height * 0.2)
                Text(String(revision.prefix(12))).offset(y: frame.size.height * 0.25)
                Canvas { context, size in
                    let digits = revision.compactMap { $0.hexDigitValue }
                    let width = size.width / CGFloat(max(1, digits.count))
                    for (i, digit) in digits.enumerated() {
                        for j in 0..<4 {
                            let rect = CGRect(x: CGFloat(i) * width,
                                y: (0.4 + CGFloat(j) * 0.05) * size.height,
                                width: width, height: size.height * 0.05)
                            let color: Color = (digit & (8 >> j)) == 0 ? Color(red: 1, green: 0, blue: 0) : Color(red: 0, green: 0, blue: 1)
                            context.fill(Path(rect), with: .color(color))
                        }
                    }
                }
            }
            .foregroundStyle(.white)
            .font(.title.bold())
        }
        .ignoresSafeArea()
    }
}
#endif
