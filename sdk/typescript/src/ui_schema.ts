/**
 * Fabushi L1 Declarative UI (`MiniAppUiSchema` v2) Builder & Validator
 *
 * Wire-compatible 1:1 with `gpui_telegram_proto::miniapp_contracts::MiniAppUiSchema`
 * for native rendering across GPUI Desktop, SwiftUI iOS, Jetpack Compose Android,
 * and Chrome Extension Message Cards / Context Inspector panels.
 */

export const MINIAPP_WIDGET_TYPES = [
  'Header',
  'Badge',
  'MetricCard',
  'Text',
  'TextInput',
  'Select',
  'Toggle',
  'Counter',
  'ListItem',
  'Button',
] as const;

export type MiniAppWidgetType = (typeof MINIAPP_WIDGET_TYPES)[number];

const WIDGET_TYPE_ALIASES: Readonly<Record<string, MiniAppWidgetType>> = {
  header: 'Header',
  badge: 'Badge',
  metric_card: 'MetricCard',
  metriccard: 'MetricCard',
  text: 'Text',
  text_input: 'TextInput',
  textinput: 'TextInput',
  select: 'Select',
  toggle: 'Toggle',
  counter: 'Counter',
  list_item: 'ListItem',
  listitem: 'ListItem',
  button: 'Button',
};

export interface MiniAppThemeParams {
  bg_color: string;
  secondary_bg_color: string;
  text_color: string;
  hint_color: string;
  button_color: string;
  button_text_color: string;
}

export const DEFAULT_MINIAPP_THEME: Readonly<MiniAppThemeParams> = {
  bg_color: '#ffffff',
  secondary_bg_color: '#f4f5f7',
  text_color: '#111827',
  hint_color: '#6b7280',
  button_color: '#2481cc',
  button_text_color: '#ffffff',
};

export interface MiniAppActionButton {
  text: string;
  color?: string;
  text_color?: string;
  is_visible: boolean;
  is_active: boolean;
  is_progress_visible: boolean;
  action_id: string;
  sends_data: boolean;
}

export interface MiniAppUiWidget {
  id: string;
  kind: MiniAppWidgetType;
  label: string;
  value: string;
  placeholder?: string;
  subtitle?: string;
  options: string[];
  action_id?: string;
  variant?: string;
  checked: boolean;
  count: number;
  min?: number;
  max?: number;
  disabled: boolean;
}

export interface MiniAppUiSchema {
  title: string;
  subtitle: string;
  theme: MiniAppThemeParams;
  widgets: MiniAppUiWidget[];
  main_button?: MiniAppActionButton;
  secondary_button?: MiniAppActionButton;
  back_button_visible: boolean;
  settings_button_visible: boolean;
  copilot_suggestions: string[];
}

export interface UiSchemaValidationResult {
  valid: boolean;
  schema?: MiniAppUiSchema;
  errors: string[];
}

export function normalizeWidgetType(raw: unknown): MiniAppWidgetType | null {
  if (typeof raw !== 'string') return null;
  if ((MINIAPP_WIDGET_TYPES as readonly string[]).includes(raw)) {
    return raw as MiniAppWidgetType;
  }
  const key = raw.trim().toLowerCase();
  return WIDGET_TYPE_ALIASES[key] ?? null;
}

function makeBaseWidget(id: string, kind: MiniAppWidgetType, label = ''): MiniAppUiWidget {
  return {
    id,
    kind,
    label,
    value: '',
    options: [],
    checked: false,
    count: 0,
    disabled: false,
  };
}

export class DeclarativeUiBuilder {
  private readonly schema: MiniAppUiSchema;

  constructor(title: string, subtitle = '') {
    this.schema = {
      title,
      subtitle,
      theme: { ...DEFAULT_MINIAPP_THEME },
      widgets: [],
      back_button_visible: false,
      settings_button_visible: false,
      copilot_suggestions: [],
    };
  }

  theme(partial: Partial<MiniAppThemeParams>): this {
    this.schema.theme = { ...this.schema.theme, ...partial };
    return this;
  }

  header(id: string, label: string, subtitle?: string): this {
    const w = makeBaseWidget(id, 'Header', label);
    if (subtitle !== undefined) w.subtitle = subtitle;
    this.schema.widgets.push(w);
    return this;
  }

  badge(id: string, label: string, variant?: 'info' | 'success' | 'warning' | 'danger' | string): this {
    const w = makeBaseWidget(id, 'Badge', label);
    if (variant !== undefined) w.variant = variant;
    this.schema.widgets.push(w);
    return this;
  }

  metricCard(id: string, label: string, value: string | number, subtitle?: string, variant?: string): this {
    const w = makeBaseWidget(id, 'MetricCard', label);
    w.value = String(value);
    if (typeof value === 'number') w.count = Math.trunc(value);
    if (subtitle !== undefined) w.subtitle = subtitle;
    if (variant !== undefined) w.variant = variant;
    this.schema.widgets.push(w);
    return this;
  }

  text(id: string, value: string, label = '', variant?: string): this {
    const w = makeBaseWidget(id, 'Text', label);
    w.value = value;
    if (variant !== undefined) w.variant = variant;
    this.schema.widgets.push(w);
    return this;
  }

  textInput(
    id: string,
    label: string,
    opts?: { value?: string; placeholder?: string; actionId?: string; disabled?: boolean },
  ): this {
    const w = makeBaseWidget(id, 'TextInput', label);
    if (opts?.value !== undefined) w.value = opts.value;
    if (opts?.placeholder !== undefined) w.placeholder = opts.placeholder;
    if (opts?.actionId !== undefined) w.action_id = opts.actionId;
    if (opts?.disabled !== undefined) w.disabled = opts.disabled;
    this.schema.widgets.push(w);
    return this;
  }

  select(
    id: string,
    label: string,
    options: string[],
    opts?: { value?: string; actionId?: string; disabled?: boolean },
  ): this {
    const w = makeBaseWidget(id, 'Select', label);
    w.options = [...options];
    w.value = opts?.value ?? options[0] ?? '';
    if (opts?.actionId !== undefined) w.action_id = opts.actionId;
    if (opts?.disabled !== undefined) w.disabled = opts.disabled;
    this.schema.widgets.push(w);
    return this;
  }

  toggle(
    id: string,
    label: string,
    checked: boolean,
    opts?: { subtitle?: string; actionId?: string; disabled?: boolean },
  ): this {
    const w = makeBaseWidget(id, 'Toggle', label);
    w.checked = checked;
    if (opts?.subtitle !== undefined) w.subtitle = opts.subtitle;
    if (opts?.actionId !== undefined) w.action_id = opts.actionId;
    if (opts?.disabled !== undefined) w.disabled = opts.disabled;
    this.schema.widgets.push(w);
    return this;
  }

  counter(
    id: string,
    label: string,
    count: number,
    opts?: { min?: number; max?: number; actionId?: string; disabled?: boolean },
  ): this {
    const w = makeBaseWidget(id, 'Counter', label);
    w.count = Math.trunc(count);
    w.value = String(w.count);
    if (opts?.min !== undefined) w.min = Math.trunc(opts.min);
    if (opts?.max !== undefined) w.max = Math.trunc(opts.max);
    if (opts?.actionId !== undefined) w.action_id = opts.actionId;
    if (opts?.disabled !== undefined) w.disabled = opts.disabled;
    this.schema.widgets.push(w);
    return this;
  }

  listItem(
    id: string,
    label: string,
    opts?: { subtitle?: string; value?: string; actionId?: string; disabled?: boolean },
  ): this {
    const w = makeBaseWidget(id, 'ListItem', label);
    if (opts?.subtitle !== undefined) w.subtitle = opts.subtitle;
    if (opts?.value !== undefined) w.value = opts.value;
    if (opts?.actionId !== undefined) w.action_id = opts.actionId;
    if (opts?.disabled !== undefined) w.disabled = opts.disabled;
    this.schema.widgets.push(w);
    return this;
  }

  button(
    id: string,
    label: string,
    actionId: string,
    opts?: { variant?: 'primary' | 'secondary' | 'danger' | 'ghost' | string; disabled?: boolean },
  ): this {
    const w = makeBaseWidget(id, 'Button', label);
    w.action_id = actionId;
    if (opts?.variant !== undefined) w.variant = opts.variant;
    if (opts?.disabled !== undefined) w.disabled = opts.disabled;
    this.schema.widgets.push(w);
    return this;
  }

  mainButton(
    text: string,
    actionId: string,
    opts?: { color?: string; textColor?: string; sendsData?: boolean; isActive?: boolean; isProgressVisible?: boolean },
  ): this {
    const btn: MiniAppActionButton = {
      text,
      is_visible: true,
      is_active: opts?.isActive ?? true,
      is_progress_visible: opts?.isProgressVisible ?? false,
      action_id: actionId,
      sends_data: opts?.sendsData ?? false,
    };
    if (opts?.color !== undefined) btn.color = opts.color;
    if (opts?.textColor !== undefined) btn.text_color = opts.textColor;
    this.schema.main_button = btn;
    return this;
  }

  secondaryButton(
    text: string,
    actionId: string,
    opts?: { color?: string; textColor?: string; sendsData?: boolean; isActive?: boolean; isProgressVisible?: boolean },
  ): this {
    const btn: MiniAppActionButton = {
      text,
      is_visible: true,
      is_active: opts?.isActive ?? true,
      is_progress_visible: opts?.isProgressVisible ?? false,
      action_id: actionId,
      sends_data: opts?.sendsData ?? false,
    };
    if (opts?.color !== undefined) btn.color = opts.color;
    if (opts?.textColor !== undefined) btn.text_color = opts.textColor;
    this.schema.secondary_button = btn;
    return this;
  }

  backButton(visible = true): this {
    this.schema.back_button_visible = visible;
    return this;
  }

  settingsButton(visible = true): this {
    this.schema.settings_button_visible = visible;
    return this;
  }

  copilotSuggestions(suggestions: string[]): this {
    this.schema.copilot_suggestions = [...suggestions];
    return this;
  }

  build(): MiniAppUiSchema {
    return structuredClone(this.schema);
  }
}

export function createUiSchema(title: string, subtitle = ''): DeclarativeUiBuilder {
  return new DeclarativeUiBuilder(title, subtitle);
}

export function validateUiSchema(input: unknown): UiSchemaValidationResult {
  const errors: string[] = [];
  if (typeof input !== 'object' || input === null || Array.isArray(input)) {
    return { valid: false, errors: ['UI schema must be a JSON object'] };
  }
  const obj = input as Record<string, unknown>;
  if (obj.title !== undefined && typeof obj.title !== 'string') {
    errors.push('title must be a string');
  }
  if (obj.subtitle !== undefined && typeof obj.subtitle !== 'string') {
    errors.push('subtitle must be a string');
  }
  const rawWidgets = obj.widgets ?? [];
  if (!Array.isArray(rawWidgets)) {
    errors.push('widgets must be an array');
    return { valid: false, errors };
  }

  const seenIds = new Set<string>();
  const normalizedWidgets: MiniAppUiWidget[] = [];

  for (let i = 0; i < rawWidgets.length; i++) {
    const raw = rawWidgets[i];
    if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) {
      errors.push(`widgets[${i}] must be an object`);
      continue;
    }
    const w = raw as Record<string, unknown>;
    if (typeof w.id !== 'string' || w.id.trim().length === 0) {
      errors.push(`widgets[${i}].id must be a non-empty string`);
      continue;
    }
    if (seenIds.has(w.id)) {
      errors.push(`Duplicate widget id "${w.id}"`);
    }
    seenIds.add(w.id);

    const kind = normalizeWidgetType(w.kind ?? w.type ?? w.widget_type ?? 'Text');
    if (!kind) {
      errors.push(`widgets[${i}] has unknown widget kind "${String(w.kind ?? w.type ?? w.widget_type)}"`);
      continue;
    }

    const minVal = typeof w.min === 'number' ? w.min : undefined;
    const maxVal = typeof w.max === 'number' ? w.max : undefined;
    if (minVal !== undefined && maxVal !== undefined && minVal > maxVal) {
      errors.push(`widgets[${i}] min (${minVal}) cannot exceed max (${maxVal})`);
    }

    const widget: MiniAppUiWidget = {
      id: w.id,
      kind,
      label: typeof w.label === 'string' ? w.label : '',
      value: typeof w.value === 'string' ? w.value : '',
      options: Array.isArray(w.options) ? w.options.map((x) => String(x)) : [],
      checked: Boolean(w.checked),
      count: typeof w.count === 'number' ? Math.trunc(w.count) : 0,
      disabled: Boolean(w.disabled),
    };
    if (typeof w.placeholder === 'string') widget.placeholder = w.placeholder;
    if (typeof w.subtitle === 'string') widget.subtitle = w.subtitle;
    if (typeof w.action_id === 'string') widget.action_id = w.action_id;
    if (typeof w.variant === 'string') widget.variant = w.variant;
    if (minVal !== undefined) widget.min = Math.trunc(minVal);
    if (maxVal !== undefined) widget.max = Math.trunc(maxVal);
    normalizedWidgets.push(widget);
  }

  if (errors.length > 0) {
    return { valid: false, errors };
  }

  const rawTheme =
    typeof obj.theme === 'object' && obj.theme !== null ? (obj.theme as Partial<MiniAppThemeParams>) : {};

  const normalized: MiniAppUiSchema = {
    title: typeof obj.title === 'string' ? obj.title : '',
    subtitle: typeof obj.subtitle === 'string' ? obj.subtitle : '',
    theme: {
      bg_color: rawTheme.bg_color ?? DEFAULT_MINIAPP_THEME.bg_color,
      secondary_bg_color: rawTheme.secondary_bg_color ?? DEFAULT_MINIAPP_THEME.secondary_bg_color,
      text_color: rawTheme.text_color ?? DEFAULT_MINIAPP_THEME.text_color,
      hint_color: rawTheme.hint_color ?? DEFAULT_MINIAPP_THEME.hint_color,
      button_color: rawTheme.button_color ?? DEFAULT_MINIAPP_THEME.button_color,
      button_text_color: rawTheme.button_text_color ?? DEFAULT_MINIAPP_THEME.button_text_color,
    },
    widgets: normalizedWidgets,
    back_button_visible: Boolean(obj.back_button_visible),
    settings_button_visible: Boolean(obj.settings_button_visible),
    copilot_suggestions: Array.isArray(obj.copilot_suggestions)
      ? obj.copilot_suggestions.map((s) => String(s))
      : [],
  };

  if (typeof obj.main_button === 'object' && obj.main_button !== null) {
    normalized.main_button = obj.main_button as MiniAppActionButton;
  }
  if (typeof obj.secondary_button === 'object' && obj.secondary_button !== null) {
    normalized.secondary_button = obj.secondary_button as MiniAppActionButton;
  }

  return { valid: true, schema: normalized, errors };
}
