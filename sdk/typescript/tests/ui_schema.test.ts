import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { createUiSchema, normalizeWidgetType, validateUiSchema } from '../src/ui_schema.ts';

describe('L1 Declarative UI (MiniAppUiSchema v2)', () => {
  it('builds a complete schema covering all 10 native widget kinds and validates cleanly', () => {
    const schema = createUiSchema('Zen Sanctuary', 'Today Merit & Dedication')
      .theme({ bg_color: '#0b0e14', text_color: '#f8fafc', button_color: '#38bdf8' })
      .header('h1', 'Global Dharma', 'Offline-first native card')
      .badge('b1', 'Official', 'success')
      .metricCard('m1', 'Merit Count', 108, 'Synced across 3 devices')
      .text('t1', 'May all beings be peaceful and free from suffering.')
      .textInput('in1', 'Dedication Note', { placeholder: 'Enter name or wish', actionId: 'set_note' })
      .select('sel1', 'Region', ['Global', 'Asia', 'Europe', 'Americas'], { value: 'Global' })
      .toggle('tog1', 'Daily Reminder', true, { subtitle: '08:00 local time', actionId: 'toggle_reminder' })
      .counter('cnt1', 'Chant Beads', 27, { min: 0, max: 108, actionId: 'set_beads' })
      .listItem('li1', 'Heart Sutra', { subtitle: 'Prajnaparamita', value: '3x', actionId: 'open_sutra' })
      .button('btn1', 'Dedicate Now', 'dedicate_merit', { variant: 'primary' })
      .mainButton('Complete Session', 'complete_session', { sendsData: true })
      .secondaryButton('Open 3D Globe', 'open_globe')
      .backButton(true)
      .settingsButton(true)
      .copilotSuggestions(['Summarize my merit streak', 'Schedule evening chant'])
      .build();

    assert.equal(schema.widgets.length, 10);
    assert.equal(schema.main_button?.action_id, 'complete_session');
    assert.equal(schema.secondary_button?.action_id, 'open_globe');
    assert.equal(schema.back_button_visible, true);

    const check = validateUiSchema(schema);
    assert.equal(check.valid, true, JSON.stringify(check.errors));
    assert.equal(check.schema?.widgets.length, 10);
  });

  it('normalizes snake_case and camelCase widget type aliases and rejects invalid bounds/duplicates', () => {
    assert.equal(normalizeWidgetType('metric_card'), 'MetricCard');
    assert.equal(normalizeWidgetType('metricCard'), 'MetricCard');
    assert.equal(normalizeWidgetType('list_item'), 'ListItem');
    assert.equal(normalizeWidgetType('unknown_widget'), null);

    const parsed = validateUiSchema({
      title: 'Card',
      widgets: [
        { id: 'w1', type: 'metric_card', label: 'Score', value: '99' },
        { id: 'w2', widget_type: 'textInput', label: 'Note' },
      ],
    });
    assert.equal(parsed.valid, true);
    assert.equal(parsed.schema?.widgets[0]?.kind, 'MetricCard');
    assert.equal(parsed.schema?.widgets[1]?.kind, 'TextInput');

    const bad = validateUiSchema({
      title: 'Bad',
      widgets: [
        { id: 'dup', kind: 'Counter', min: 10, max: 5 },
        { id: 'dup', kind: 'Text' },
      ],
    });
    assert.equal(bad.valid, false);
    assert.ok(bad.errors.some((e) => e.includes('min (10) cannot exceed max (5)')));
    assert.ok(bad.errors.some((e) => e.includes('Duplicate widget id')));
  });
});
