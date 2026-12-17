import SwiftUI

struct DoneStep: View {
    @ObservedObject var app: AppModel
    let finish: () -> Void
    @AppStorage(WeeklyReview.enabledKey) private var weeklyReview = true

    var body: some View {
        VStack(spacing: 0) {
            WavingMark(size: 64)
                .padding(.bottom, 10)
            Text("You're set up").textStyle(.title).padding(.bottom, 6)
            Text("Your agents check That Thing before they start, and offer to save what they learn.")
                .textStyle(.bodyLarge, Palette.text2)
                .multilineTextAlignment(.center)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: 420)
                .padding(.bottom, 22)
            VStack(spacing: 0) {
                SettingRow(title: "Save anything, with one line on why", detail: "Works in any app") {
                    Kbd(app.captureShortcut.display)
                }
                SettingRow(title: "Ask any agent what you saved", detail: "\u{201C}What did I save about pricing?\u{201D}")
                SwitchRow(
                    title: "Sunday review, 5 minutes", detail: "Add missing reasons, file the Inbox, fix stale notes",
                    isOn: $weeklyReview)
            }
            .hairline(.bottom)
            .frame(maxWidth: 460)
            .padding(.bottom, 24)
            Button("Open That Thing") {
                WeeklyReview.set(enabled: weeklyReview)
                finish()
            }
            .buttonStyle(.primary)
            .keyboardShortcut(.defaultAction)
        }
        .padding(.horizontal, 60)
        .padding(.bottom, 20)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}

/// The mark with its waves moving gently, still when Reduce Motion is on.
private struct WavingMark: View {
    let size: CGFloat

    var body: some View {
        if Motion.reduceMotion {
            ThatThingMark(size: size)
        } else {
            TimelineView(.animation) { context in
                let t = context.date.timeIntervalSinceReferenceDate
                ThatThingMark(size: size, pulses: (0..<ThatThingMark.waveCount).map { 1 + 0.18 * CGFloat(sin(t * 2.6 - Double($0) * 0.4)) })
            }
        }
    }
}
