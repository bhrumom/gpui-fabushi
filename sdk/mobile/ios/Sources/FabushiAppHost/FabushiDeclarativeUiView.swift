import SwiftUI

// MARK: - L1 Declarative UI (`MiniAppUiSchema` v2) Codable Models

public enum MiniAppWidgetType: String, Codable, Sendable, Equatable, CaseIterable {
    case header = "Header"
    case badge = "Badge"
    case metricCard = "MetricCard"
    case text = "Text"
    case textInput = "TextInput"
    case select = "Select"
    case toggle = "Toggle"
    case counter = "Counter"
    case listItem = "ListItem"
    case button = "Button"

    public init(from decoder: Decoder) throws {
        let container = try decoder.singleValueContainer()
        let raw = try container.decode(String.self)
        switch raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() {
        case "header": self = .header
        case "badge": self = .badge
        case "metriccard", "metric_card": self = .metricCard
        case "text": self = .text
        case "textinput", "text_input": self = .textInput
        case "select": self = .select
        case "toggle": self = .toggle
        case "counter": self = .counter
        case "listitem", "list_item": self = .listItem
        case "button": self = .button
        default: self = .text
        }
    }
}

public struct MiniAppThemeParams: Codable, Sendable, Equatable {
    public let bgColor: String
    public let secondaryBgColor: String
    public let textColor: String
    public let hintColor: String
    public let buttonColor: String
    public let buttonTextColor: String

    enum CodingKeys: String, CodingKey {
        case bgColor = "bg_color"
        case secondaryBgColor = "secondary_bg_color"
        case textColor = "text_color"
        case hintColor = "hint_color"
        case buttonColor = "button_color"
        case buttonTextColor = "button_text_color"
    }

    public init(
        bgColor: String = "#ffffff",
        secondaryBgColor: String = "#f4f5f7",
        textColor: String = "#111827",
        hintColor: String = "#6b7280",
        buttonColor: String = "#2481cc",
        buttonTextColor: String = "#ffffff"
    ) {
        self.bgColor = bgColor
        self.secondaryBgColor = secondaryBgColor
        self.textColor = textColor
        self.hintColor = hintColor
        self.buttonColor = buttonColor
        self.buttonTextColor = buttonTextColor
    }
}

public struct MiniAppActionButton: Codable, Sendable, Equatable {
    public let text: String
    public let color: String?
    public let textColor: String?
    public let isVisible: Bool
    public let isActive: Bool
    public let isProgressVisible: Bool
    public let actionId: String
    public let sendsData: Bool

    enum CodingKeys: String, CodingKey {
        case text
        case color
        case textColor = "text_color"
        case isVisible = "is_visible"
        case isActive = "is_active"
        case isProgressVisible = "is_progress_visible"
        case actionId = "action_id"
        case sendsData = "sends_data"
    }

    public init(
        text: String,
        color: String? = nil,
        textColor: String? = nil,
        isVisible: Bool = true,
        isActive: Bool = true,
        isProgressVisible: Bool = false,
        actionId: String = "",
        sendsData: Bool = false
    ) {
        self.text = text
        self.color = color
        self.textColor = textColor
        self.isVisible = isVisible
        self.isActive = isActive
        self.isProgressVisible = isProgressVisible
        self.actionId = actionId
        self.sendsData = sendsData
    }
}

public struct MiniAppUiWidget: Codable, Sendable, Equatable, Identifiable {
    public let id: String
    public let kind: MiniAppWidgetType
    public let label: String
    public let value: String
    public let placeholder: String?
    public let subtitle: String?
    public let options: [String]
    public let actionId: String?
    public let variant: String?
    public let checked: Bool
    public let count: Int64
    public let min: Int64?
    public let max: Int64?
    public let disabled: Bool

    enum CodingKeys: String, CodingKey {
        case id, kind, label, value, placeholder, subtitle, options, variant, checked, count, min, max, disabled
        case actionId = "action_id"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.id = try c.decode(String.self, forKey: .id)
        self.kind = (try? c.decode(MiniAppWidgetType.self, forKey: .kind)) ?? .text
        self.label = (try? c.decode(String.self, forKey: .label)) ?? ""
        self.value = (try? c.decode(String.self, forKey: .value)) ?? ""
        self.placeholder = try? c.decodeIfPresent(String.self, forKey: .placeholder)
        self.subtitle = try? c.decodeIfPresent(String.self, forKey: .subtitle)
        self.options = (try? c.decode([String].self, forKey: .options)) ?? []
        self.actionId = try? c.decodeIfPresent(String.self, forKey: .actionId)
        self.variant = try? c.decodeIfPresent(String.self, forKey: .variant)
        self.checked = (try? c.decode(Bool.self, forKey: .checked)) ?? false
        self.count = (try? c.decode(Int64.self, forKey: .count)) ?? 0
        self.min = try? c.decodeIfPresent(Int64.self, forKey: .min)
        self.max = try? c.decodeIfPresent(Int64.self, forKey: .max)
        self.disabled = (try? c.decode(Bool.self, forKey: .disabled)) ?? false
    }

    public init(
        id: String,
        kind: MiniAppWidgetType,
        label: String = "",
        value: String = "",
        placeholder: String? = nil,
        subtitle: String? = nil,
        options: [String] = [],
        actionId: String? = nil,
        variant: String? = nil,
        checked: Bool = false,
        count: Int64 = 0,
        min: Int64? = nil,
        max: Int64? = nil,
        disabled: Bool = false
    ) {
        self.id = id
        self.kind = kind
        self.label = label
        self.value = value
        self.placeholder = placeholder
        self.subtitle = subtitle
        self.options = options
        self.actionId = actionId
        self.variant = variant
        self.checked = checked
        self.count = count
        self.min = min
        self.max = max
        self.disabled = disabled
    }
}

public struct MiniAppUiSchema: Codable, Sendable, Equatable {
    public let title: String
    public let subtitle: String
    public let theme: MiniAppThemeParams
    public let widgets: [MiniAppUiWidget]
    public let mainButton: MiniAppActionButton?
    public let secondaryButton: MiniAppActionButton?
    public let backButtonVisible: Bool
    public let settingsButtonVisible: Bool
    public let copilotSuggestions: [String]

    enum CodingKeys: String, CodingKey {
        case title, subtitle, theme, widgets
        case mainButton = "main_button"
        case secondaryButton = "secondary_button"
        case backButtonVisible = "back_button_visible"
        case settingsButtonVisible = "settings_button_visible"
        case copilotSuggestions = "copilot_suggestions"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.title = (try? c.decode(String.self, forKey: .title)) ?? ""
        self.subtitle = (try? c.decode(String.self, forKey: .subtitle)) ?? ""
        self.theme = (try? c.decode(MiniAppThemeParams.self, forKey: .theme)) ?? MiniAppThemeParams()
        self.widgets = (try? c.decode([MiniAppUiWidget].self, forKey: .widgets)) ?? []
        self.mainButton = try? c.decodeIfPresent(MiniAppActionButton.self, forKey: .mainButton)
        self.secondaryButton = try? c.decodeIfPresent(MiniAppActionButton.self, forKey: .secondaryButton)
        self.backButtonVisible = (try? c.decode(Bool.self, forKey: .backButtonVisible)) ?? false
        self.settingsButtonVisible = (try? c.decode(Bool.self, forKey: .settingsButtonVisible)) ?? false
        self.copilotSuggestions = (try? c.decode([String].self, forKey: .copilotSuggestions)) ?? []
    }

    public init(
        title: String,
        subtitle: String = "",
        theme: MiniAppThemeParams = MiniAppThemeParams(),
        widgets: [MiniAppUiWidget] = [],
        mainButton: MiniAppActionButton? = nil,
        secondaryButton: MiniAppActionButton? = nil,
        backButtonVisible: Bool = false,
        settingsButtonVisible: Bool = false,
        copilotSuggestions: [String] = []
    ) {
        self.title = title
        self.subtitle = subtitle
        self.theme = theme
        self.widgets = widgets
        self.mainButton = mainButton
        self.secondaryButton = secondaryButton
        self.backButtonVisible = backButtonVisible
        self.settingsButtonVisible = settingsButtonVisible
        self.copilotSuggestions = copilotSuggestions
    }
}

// MARK: - Dispatched User Action Payload

public struct FabushiDeclarativeUiAction: Sendable, Equatable {
    public let widgetId: String
    public let actionId: String
    public let stringValue: String?
    public let boolValue: Bool?
    public let intValue: Int64?

    public init(
        widgetId: String,
        actionId: String,
        stringValue: String? = nil,
        boolValue: Bool? = nil,
        intValue: Int64? = nil
    ) {
        self.widgetId = widgetId
        self.actionId = actionId
        self.stringValue = stringValue
        self.boolValue = boolValue
        self.intValue = intValue
    }
}

// MARK: - Native SwiftUI L1 Declarative Renderer

/// Native SwiftUI renderer for `MiniAppUiSchema` v2 (zero WebView overhead).
/// Renders all 10 canonical widget kinds for Message Cards and Context Inspector panels.
public struct FabushiDeclarativeUiView: View {
    public let schema: MiniAppUiSchema
    public let onAction: (FabushiDeclarativeUiAction) -> Void

    @State private var textValues: [String: String] = [:]
    @State private var selectValues: [String: String] = [:]
    @State private var toggleValues: [String: Bool] = [:]
    @State private var counterValues: [String: Int64] = [:]

    public init(
        schema: MiniAppUiSchema,
        onAction: @escaping (FabushiDeclarativeUiAction) -> Void
    ) {
        self.schema = schema
        self.onAction = onAction
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            if !schema.title.isEmpty {
                VStack(alignment: .leading, spacing: 2) {
                    Text(schema.title)
                        .font(.headline)
                        .foregroundStyle(Color(fabushiHex: schema.theme.textColor))
                    if !schema.subtitle.isEmpty {
                        Text(schema.subtitle)
                            .font(.subheadline)
                            .foregroundStyle(Color(fabushiHex: schema.theme.hintColor))
                    }
                }
            }

            ForEach(schema.widgets) { widget in
                widgetView(for: widget)
            }

            if !schema.copilotSuggestions.isEmpty {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 8) {
                        ForEach(schema.copilotSuggestions, id: \.self) { suggestion in
                            Button(suggestion) {
                                onAction(
                                    FabushiDeclarativeUiAction(
                                        widgetId: "copilot_suggestion",
                                        actionId: "copilot_prompt",
                                        stringValue: suggestion
                                    )
                                )
                            }
                            .font(.caption.weight(.medium))
                            .padding(.horizontal, 10)
                            .padding(.vertical, 6)
                            .background(Color(fabushiHex: schema.theme.secondaryBgColor), in: Capsule())
                        }
                    }
                }
            }

            if schema.secondaryButton?.isVisible == true || schema.mainButton?.isVisible == true {
                HStack(spacing: 10) {
                    if let sec = schema.secondaryButton, sec.isVisible {
                        actionButtonView(sec, widgetId: "secondary_button", isPrimary: false)
                    }
                    if let main = schema.mainButton, main.isVisible {
                        actionButtonView(main, widgetId: "main_button", isPrimary: true)
                    }
                }
                .padding(.top, 4)
            }
        }
        .padding(14)
        .background(Color(fabushiHex: schema.theme.bgColor), in: RoundedRectangle(cornerRadius: 14))
        .onAppear(perform: seedInitialState)
    }

    @ViewBuilder
    private func widgetView(for widget: MiniAppUiWidget) -> some View {
        switch widget.kind {
        case .header:
            VStack(alignment: .leading, spacing: 2) {
                Text(widget.label)
                    .font(.title3.bold())
                    .foregroundStyle(Color(fabushiHex: schema.theme.textColor))
                if let sub = widget.subtitle, !sub.isEmpty {
                    Text(sub)
                        .font(.caption)
                        .foregroundStyle(Color(fabushiHex: schema.theme.hintColor))
                }
            }

        case .badge:
            Text(widget.label)
                .font(.caption.weight(.semibold))
                .padding(.horizontal, 10)
                .padding(.vertical, 4)
                .background(badgeColor(widget.variant).opacity(0.16), in: Capsule())
                .foregroundStyle(badgeColor(widget.variant))

        case .metricCard:
            VStack(alignment: .leading, spacing: 4) {
                Text(widget.label)
                    .font(.caption)
                    .foregroundStyle(Color(fabushiHex: schema.theme.hintColor))
                Text(widget.value.isEmpty ? "\(widget.count)" : widget.value)
                    .font(.title2.bold().monospacedDigit())
                    .foregroundStyle(Color(fabushiHex: schema.theme.textColor))
                if let sub = widget.subtitle, !sub.isEmpty {
                    Text(sub)
                        .font(.caption2)
                        .foregroundStyle(Color(fabushiHex: schema.theme.hintColor))
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(12)
            .background(Color(fabushiHex: schema.theme.secondaryBgColor), in: RoundedRectangle(cornerRadius: 10))

        case .text:
            VStack(alignment: .leading, spacing: 2) {
                if !widget.label.isEmpty {
                    Text(widget.label)
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(Color(fabushiHex: schema.theme.hintColor))
                }
                Text(widget.value)
                    .font(.body)
                    .foregroundStyle(Color(fabushiHex: schema.theme.textColor))
            }

        case .textInput:
            VStack(alignment: .leading, spacing: 4) {
                if !widget.label.isEmpty {
                    Text(widget.label)
                        .font(.caption.weight(.medium))
                        .foregroundStyle(Color(fabushiHex: schema.theme.hintColor))
                }
                TextField(
                    widget.placeholder ?? widget.label,
                    text: Binding(
                        get: { textValues[widget.id] ?? widget.value },
                        set: { newValue in
                            textValues[widget.id] = newValue
                            onAction(
                                FabushiDeclarativeUiAction(
                                    widgetId: widget.id,
                                    actionId: widget.actionId ?? "text_change",
                                    stringValue: newValue
                                )
                            )
                        }
                    )
                )
                .textFieldStyle(.roundedBorder)
                .disabled(widget.disabled)
            }

        case .select:
            HStack {
                Text(widget.label)
                    .font(.subheadline)
                    .foregroundStyle(Color(fabushiHex: schema.theme.textColor))
                Spacer()
                Picker(
                    widget.label,
                    selection: Binding(
                        get: { selectValues[widget.id] ?? widget.value },
                        set: { newValue in
                            selectValues[widget.id] = newValue
                            onAction(
                                FabushiDeclarativeUiAction(
                                    widgetId: widget.id,
                                    actionId: widget.actionId ?? "select_change",
                                    stringValue: newValue
                                )
                            )
                        }
                    )
                ) {
                    ForEach(widget.options, id: \.self) { opt in
                        Text(opt).tag(opt)
                    }
                }
                .disabled(widget.disabled)
            }

        case .toggle:
            Toggle(
                isOn: Binding(
                    get: { toggleValues[widget.id] ?? widget.checked },
                    set: { newValue in
                        toggleValues[widget.id] = newValue
                        onAction(
                            FabushiDeclarativeUiAction(
                                widgetId: widget.id,
                                actionId: widget.actionId ?? "toggle_change",
                                boolValue: newValue
                            )
                        )
                    }
                )
            ) {
                VStack(alignment: .leading, spacing: 2) {
                    Text(widget.label)
                        .font(.subheadline)
                        .foregroundStyle(Color(fabushiHex: schema.theme.textColor))
                    if let sub = widget.subtitle, !sub.isEmpty {
                        Text(sub)
                            .font(.caption)
                            .foregroundStyle(Color(fabushiHex: schema.theme.hintColor))
                    }
                }
            }
            .disabled(widget.disabled)

        case .counter:
            let current = counterValues[widget.id] ?? widget.count
            let minVal = widget.min ?? Int64.min
            let maxVal = widget.max ?? Int64.max
            HStack {
                Text(widget.label)
                    .font(.subheadline)
                    .foregroundStyle(Color(fabushiHex: schema.theme.textColor))
                Spacer()
                Stepper(
                    "\(current)",
                    value: Binding(
                        get: { current },
                        set: { next in
                            let clamped = Swift.min(maxVal, Swift.max(minVal, next))
                            counterValues[widget.id] = clamped
                            onAction(
                                FabushiDeclarativeUiAction(
                                    widgetId: widget.id,
                                    actionId: widget.actionId ?? "counter_change",
                                    intValue: clamped
                                )
                            )
                        }
                    ),
                    in: minVal...maxVal
                )
                .labelsHidden()
                .disabled(widget.disabled)
                Text("\(current)")
                    .font(.subheadline.bold().monospacedDigit())
                    .frame(minWidth: 36, alignment: .trailing)
            }

        case .listItem:
            Button {
                onAction(
                    FabushiDeclarativeUiAction(
                        widgetId: widget.id,
                        actionId: widget.actionId ?? "list_item_tap",
                        stringValue: widget.value
                    )
                )
            } label: {
                HStack {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(widget.label)
                            .font(.subheadline.weight(.medium))
                            .foregroundStyle(Color(fabushiHex: schema.theme.textColor))
                        if let sub = widget.subtitle, !sub.isEmpty {
                            Text(sub)
                                .font(.caption)
                                .foregroundStyle(Color(fabushiHex: schema.theme.hintColor))
                        }
                    }
                    Spacer()
                    if !widget.value.isEmpty {
                        Text(widget.value)
                            .font(.caption.weight(.semibold))
                            .foregroundStyle(Color(fabushiHex: schema.theme.hintColor))
                    }
                    Image(systemName: "chevron.right")
                        .font(.caption)
                        .foregroundStyle(Color(fabushiHex: schema.theme.hintColor))
                }
                .padding(10)
                .background(Color(fabushiHex: schema.theme.secondaryBgColor), in: RoundedRectangle(cornerRadius: 8))
            }
            .buttonStyle(.plain)
            .disabled(widget.disabled)

        case .button:
            Button {
                onAction(
                    FabushiDeclarativeUiAction(
                        widgetId: widget.id,
                        actionId: widget.actionId ?? widget.id
                    )
                )
            } label: {
                Text(widget.label)
                    .font(.subheadline.weight(.semibold))
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 10)
                    .background(buttonBackground(widget.variant), in: RoundedRectangle(cornerRadius: 10))
                    .foregroundStyle(buttonForeground(widget.variant))
            }
            .buttonStyle(.plain)
            .disabled(widget.disabled)
        }
    }

    @ViewBuilder
    private func actionButtonView(
        _ btn: MiniAppActionButton,
        widgetId: String,
        isPrimary: Bool
    ) -> some View {
        Button {
            onAction(
                FabushiDeclarativeUiAction(
                    widgetId: widgetId,
                    actionId: btn.actionId.isEmpty ? widgetId : btn.actionId
                )
            )
        } label: {
            HStack(spacing: 6) {
                if btn.isProgressVisible {
                    ProgressView()
                        .controlSize(.small)
                }
                Text(btn.text)
                    .font(.subheadline.weight(.semibold))
            }
            .frame(maxWidth: .infinity)
            .padding(.vertical, 11)
            .background(
                Color(fabushiHex: btn.color ?? (isPrimary ? schema.theme.buttonColor : schema.theme.secondaryBgColor)),
                in: RoundedRectangle(cornerRadius: 10)
            )
            .foregroundStyle(
                Color(fabushiHex: btn.textColor ?? (isPrimary ? schema.theme.buttonTextColor : schema.theme.textColor))
            )
        }
        .buttonStyle(.plain)
        .disabled(!btn.isActive)
    }

    private func seedInitialState() {
        for w in schema.widgets {
            if textValues[w.id] == nil { textValues[w.id] = w.value }
            if selectValues[w.id] == nil { selectValues[w.id] = w.value }
            if toggleValues[w.id] == nil { toggleValues[w.id] = w.checked }
            if counterValues[w.id] == nil { counterValues[w.id] = w.count }
        }
    }

    private func badgeColor(_ variant: String?) -> Color {
        switch variant?.lowercased() {
        case "success": return .green
        case "warning": return .orange
        case "danger", "error": return .red
        default: return .blue
        }
    }

    private func buttonBackground(_ variant: String?) -> Color {
        switch variant?.lowercased() {
        case "danger": return .red
        case "secondary": return Color(fabushiHex: schema.theme.secondaryBgColor)
        case "ghost": return .clear
        default: return Color(fabushiHex: schema.theme.buttonColor)
        }
    }

    private func buttonForeground(_ variant: String?) -> Color {
        switch variant?.lowercased() {
        case "secondary", "ghost": return Color(fabushiHex: schema.theme.textColor)
        default: return Color(fabushiHex: schema.theme.buttonTextColor)
        }
    }
}

private extension Color {
    init(fabushiHex hex: String) {
        let cleaned = hex.trimmingCharacters(in: CharacterSet.alphanumerics.inverted)
        var int: UInt64 = 0
        Scanner(string: cleaned).scanHexInt64(&int)
        let r, g, b: Double
        if cleaned.count == 6 {
            r = Double((int >> 16) & 0xff) / 255.0
            g = Double((int >> 8) & 0xff) / 255.0
            b = Double(int & 0xff) / 255.0
        } else {
            r = 0.14; g = 0.51; b = 0.80
        }
        self.init(.sRGB, red: r, green: g, blue: b, opacity: 1.0)
    }
}
