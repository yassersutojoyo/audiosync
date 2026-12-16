import SwiftUI

// The output device volume hint in the main window and the menu bar panel
// (S198 to S200); what they show comes from DeviceVolume.swift.

/// The hint on its own line under a switched-on local output's volume
/// slider: a decorative glyph, the hint text (one VoiceOver element whose
/// label names the output, with a tooltip that explains it) and the fix as a
/// borderless link after it. It comes and goes with the decision without
/// taking focus or being announced; the row moves keyboard focus from the
/// fix to its slider before a fix.
struct DeviceVolumeLine: View {
    let shown: DeviceVolumePresentation
    /// Keyboard focus on the fix, so the row can move it to the slider
    /// before the fix (and with it the button) goes away.
    let fixFocused: FocusState<Bool>.Binding
    let fix: () -> Void

    var body: some View {
        HStack(spacing: 4) {
            Image(systemName: shown.symbol)
                .imageScale(.small)
                .accessibilityHidden(true)
            Text(shown.text)
                .lineLimit(1)
                .help(shown.help)
                .accessibilityLabel(shown.label)
                .layarKey(shown.label)
            Button(action: fix) {
                Text(shown.fixTitle)
                    .font(.caption.weight(.semibold))
                    // Primary text, like the notices' links: the brand teal can
                    // fall below 4.5:1 on a playing row.
                    .foregroundStyle(.primary)
            }
            .buttonStyle(.plain)
            .fixedSize()
            .focused(fixFocused)
            .accessibilityLabel(shown.fixLabel)
            .layarKey(shown.fixLabel)
        }
        .font(.caption)
        // The secondary text style, at least 4.5:1 in light and dark (Brand.swift).
        .foregroundStyle(Brand.secondaryText)
    }
}

/// The line under the master volume while nothing is silent.
struct MasterLineText: View {
    let text: String

    var body: some View {
        Text(text)
            .font(.caption)
            .foregroundStyle(Brand.secondaryText)
            .fixedSize(horizontal: false, vertical: true)
            .layarKey(text)
    }
}

/// What the master does to a speaker or a zone, under its name or slider.
struct MasterNoteText: View {
    let note: MasterRowNote
    let text: UIStrings

    var body: some View {
        Text(text.masterRowNote(note))
            .font(.caption)
            .foregroundStyle(note == .atItsNumber ? Brand.tealText : Brand.secondaryText)
    }
}

/// Why every other speaker is silent, under the master volume's slider in the
/// main window and the panel, with the unmute while the Mac is muted.
struct MasterSilenceLine: View {
    let silence: MasterSilence
    let model: AppModel
    let text: UIStrings
    let unmuteFocused: FocusState<Bool>.Binding
    /// Keyboard focus on the unmute moves to the slider before the button goes.
    let focusSlider: () -> Void

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Text(text.masterSilence(silence))
                .fixedSize(horizontal: false, vertical: true)
            if silence == .muted {
                Button {
                    if unmuteFocused.wrappedValue { focusSlider() }
                    model.actions.unmuteMac()
                } label: {
                    Text(text.unmuteMac)
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(.primary)
                        .padding(.vertical, 4)
                        .padding(.horizontal, 6)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .fixedSize()
                // The larger target leaves the line as it was.
                .padding(.vertical, -4)
                .padding(.horizontal, -6)
                .focused(unmuteFocused)
                .layarKey(text.unmuteMac)
            }
        }
        .font(.caption)
        .foregroundStyle(Brand.secondaryText)
    }
}

/// The compact panel's glyph for a switched-on local output, in the slot of
/// the availability note: information, not a warning, and no button (the
/// fix is in the main window). The row's VoiceOver hint carries the text.
struct DeviceVolumeBadge: View {
    let glyph: DeviceVolumeGlyph

    var body: some View {
        Image(systemName: glyph.symbol)
            .imageScale(.small)
            .font(.caption)
            .foregroundStyle(Brand.secondaryText)
            .help(glyph.tooltip)
            .accessibilityHidden(true)
    }
}
