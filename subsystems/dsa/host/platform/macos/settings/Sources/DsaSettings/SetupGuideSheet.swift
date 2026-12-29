import DsaSettingsCore
import SwiftUI

/// Shows the first setup over the settings window: once by itself after a new installation, and
/// whenever the General page opens it again.
struct FirstSetup: ViewModifier {
    @ObservedObject var guide: SetupGuide
    let settings: SettingsViewModel

    func body(content: Content) -> some View {
        content
            .task {
                await settings.load()
                if settings.firstSetupDue {
                    // A service that is away since is said by the page behind.
                    await guide.open()
                }
            }
            .sheet(isPresented: $guide.isShown) {
                Task {
                    await guide.leave()
                    // The pages behind show what the first setup changed.
                    await settings.load()
                }
            } content: {
                SetupGuideSheet(guide: guide)
            }
    }
}

/// The first setup: the steps on the left, the open one beside them, and the buttons below.
struct SetupGuideSheet: View {
    @ObservedObject var guide: SetupGuide

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 0) {
                steps
                Divider()
                step
            }
            Divider()
            buttons
        }
        .frame(minWidth: 560, idealWidth: 800, minHeight: 440, idealHeight: 600)
        .onAppear { tell() }
        .onChange(of: guide.at) { _ in tell() }
    }

    /// The page changed under whoever does not see it.
    private func tell() {
        if let step = guide.current {
            Announce.say(AccessibleText.notice(appText, title: step.title, message: step.text))
        }
    }

    private var steps: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 2) {
                ForEach(Array(guide.steps.enumerated()), id: \.element.id) { index, step in
                    let isCurrent = index == guide.at
                    Button {
                        Task { await guide.open(step: index) }
                    } label: {
                        Text(step.title)
                            .fontWeight(isCurrent ? .semibold : .regular)
                            .multilineTextAlignment(.leading)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(.horizontal, 10)
                            .padding(.vertical, 7)
                            .background(isCurrent ? AnyShapeStyle(.selection) : AnyShapeStyle(.clear),
                                        in: RoundedRectangle(cornerRadius: 6))
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .disabled(!guide.canOpen(index))
                    .accessibilityAddTraits(isCurrent ? .isSelected : [])
                }
            }
            .padding(10)
        }
        .frame(width: 200)
        .accessibilityElement(children: .contain)
        .accessibilityLabel(T("FirstSetup_Steps"))
    }

    private var step: some View {
        Form {
            if let step = guide.current {
                if guide.isChoosing {
                    Section(heading: step.title) {
                        Note(text: step.text)
                        choices(step)
                    }
                    if guide.isLast {
                        last
                    }
                } else {
                    Section(heading: step.title) {
                        ForEach(guide.tasks) { task in
                            TaskRow(title: task.title, detail: guide.stateText(task), state: task.state)
                        }
                    }
                }
            }
            BannerSection(shown: !guide.result.isEmpty, kind: guide.phase == .done ? .success : .info,
                          title: "", message: guide.result)
            BannerSection(shown: !guide.problem.isEmpty, kind: .warning, title: "", message: guide.problem)
        }
        .settingsPage()
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        // Each step starts at its top.
        .id(guide.at)
    }

    @ViewBuilder
    private func choices(_ step: GuideStep) -> some View {
        ForEach(step.choices) { choice in
            ChoiceRow(choice: choice, isRadio: step.isSingle, isRecommended: guide.isRecommended(choice)) {
                guide.choose(choice.id, $0)
            }
        }
    }

    /// The last step: what was chosen, and what is downloaded and under whose terms.
    @ViewBuilder
    private var last: some View {
        Section {
            ForEach(guide.summary) { line in
                ValueRow(title: line.title, value: line.value)
            }
        }
        if guide.phase == .asking {
            Section {
                ProgressView().controlSize(.small)
                    .accessibilityLabel(T("FirstSetup_Downloads"))
            }
        }
        if !guide.downloads.isEmpty {
            Section(heading: T("FirstSetup_Downloads")) {
                ForEach(guide.downloads) { download in
                    HStack {
                        RowLabel(title: download.title, detail: download.detail)
                        Spacer()
                        if !download.termsUrl.isEmpty {
                            Button(T("FirstSetup_Terms")) { Shell.open(link: download.termsUrl) }
                                .buttonStyle(.link)
                                .accessibilityLabel(AccessibleText.itemName(
                                    appText, label: T("FirstSetup_Terms"), item: download.title))
                        }
                    }
                }
                if guide.hasTerms {
                    Note(text: T("FirstSetup_Terms_Notice"))
                }
            }
        }
    }

    private var buttons: some View {
        HStack {
            Button(guide.leaveText) {
                if guide.isWorking {
                    // The sheet stays, to show how it ended.
                    guide.stop()
                } else {
                    guide.isShown = false
                }
            }
            .keyboardShortcut(.cancelAction)
            .disabled(guide.phase == .stopping)
            Spacer()
            if guide.canGoBack {
                Button(T("Guide_Back")) { Task { await guide.back() } }
            }
            if let next = guide.nextText {
                Button(next) { Task { await guide.next() } }
                    .keyboardShortcut(.defaultAction)
                    .disabled(!guide.canGoOn)
            }
        }
        .padding(16)
    }
}

/// A choice: a radio button where one of the step's choices is made, a check box otherwise.
private struct ChoiceRow: View {
    let choice: GuideChoice
    let isRadio: Bool
    let isRecommended: Bool
    let choose: (Bool) -> Void

    private var detail: String {
        [choice.text, choice.note].filter { !$0.isEmpty }.joined(separator: "\n")
    }

    private var label: some View {
        HStack(alignment: .firstTextBaseline) {
            RowLabel(title: choice.title, detail: detail)
            Spacer(minLength: 8)
            if isRecommended {
                Text(T("Guide_Recommended")).font(.footnote).foregroundStyle(.secondary)
            }
        }
    }

    /// What VoiceOver calls it.
    private var name: String {
        isRecommended
            ? AccessibleText.itemName(appText, label: T("Guide_Recommended"), item: choice.title)
            : choice.title
    }

    var body: some View {
        Group {
            if isRadio {
                // One radio button of a group of one, since each has words of its own under it.
                Picker(selection: Binding(get: { choice.isChosen }, set: { _ in choose(true) })) {
                    label.tag(true)
                } label: {
                    EmptyView()
                }
                .pickerStyle(.radioGroup)
                .labelsHidden()
                .accessibilityLabel(name)
            } else {
                Toggle(isOn: Binding(get: { choice.isChosen }, set: choose)) { label }
                    .toggleStyle(.checkbox)
                    .accessibilityLabel(name)
            }
        }
        .disabled(!choice.canChange)
        .accessibilityHint(detail)
    }
}

/// Something that is being done, and how it stands.
private struct TaskRow: View {
    let title: String
    let detail: String
    let state: GuideTask.State

    var body: some View {
        HStack {
            RowLabel(title: title, detail: detail)
            Spacer()
            switch state {
            case .working:
                ProgressView().controlSize(.small).accessibilityLabel(title)
            case .done:
                Image(systemName: "checkmark.circle.fill").foregroundStyle(.green).accessibilityHidden(true)
            case .failed:
                Image(systemName: "xmark.octagon.fill").foregroundStyle(.red).accessibilityHidden(true)
            case .waiting, .canceled:
                EmptyView()
            }
        }
    }
}
