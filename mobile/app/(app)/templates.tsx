import { Stack } from 'expo-router';
import { useEffect, useRef, useState } from 'react';
import { Alert, ScrollView, Text, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import type { MemloreErrorCode, Template } from '@/modules/memlore-core';
import { ActionButton } from '@/src/components/ActionButton';
import { ErrorText } from '@/src/components/ErrorText';
import { FormError } from '@/src/components/FormScreen';
import { templateLabel, templateSymbol } from '@/src/components/TemplatePicker';
import { Card } from '@/src/components/ui/Card';
import { EmptyState } from '@/src/components/ui/EmptyState';
import { FadeIn } from '@/src/components/ui/FadeIn';
import { FormCard } from '@/src/components/ui/FormCard';
import { IconButton } from '@/src/components/ui/IconButton';
import { ListRow } from '@/src/components/ui/ListRow';
import { type Menu, MenuSheet } from '@/src/components/ui/MenuSheet';
import { SectionHeader } from '@/src/components/ui/SectionHeader';
import { Sheet } from '@/src/components/ui/Sheet';
import { TextField } from '@/src/components/ui/TextField';
import { useDelayed } from '@/src/hooks/useDelayed';
import { useTemplates } from '@/src/hooks/useTemplates';
import { t } from '@/src/i18n';

/** The form sheet: closed, a new template, or the custom template being edited. */
type FormTarget = { kind: 'closed' } | { kind: 'new' } | { kind: 'edit'; template: Template };

/**
 * Settings > Templates (desktop TemplatesSettings): the user's own, then the
 * built-ins, read-only. A tap on a custom template edits its name and
 * description; its menu also deletes it after a confirmation. Content is never
 * edited here: saving stores none (desktop's form does the same).
 */
export default function TemplatesScreen() {
  const list = useTemplates();
  const [form, setForm] = useState<FormTarget>({ kind: 'closed' });
  const [menu, setMenu] = useState<Menu | null>(null);
  // A delete that failed for another reason than a lock.
  const [changeFailed, setChangeFailed] = useState(false);
  const showSpinner = useDelayed(list.loading && list.templates.length === 0);
  const builtIns = list.templates
    .filter((tpl) => tpl.isPredefined)
    .sort((a, b) => a.sortOrder - b.sortOrder);
  const custom = list.templates.filter((tpl) => !tpl.isPredefined);

  async function remove(template: Template) {
    setChangeFailed(false);
    const code = await list.deleteTemplate(template.id);
    // A lock shows the unlock screen; a template already gone leaves the reloaded list.
    if (code !== null && code !== 'ERR_LOCKED' && code !== 'ERR_NOT_FOUND') setChangeFailed(true);
  }

  function confirmDelete(template: Template) {
    // Desktop shows the name in bold, then "will be removed."
    const body = `${template.name} ${t('settings:templates_section.delete_removed')}`;
    Alert.alert(t('settings:templates_section.delete_title'), body, [
      { text: t('settings:templates_section.cancel'), style: 'cancel' },
      {
        text: t('settings:templates_section.delete'),
        style: 'destructive',
        onPress: () => void remove(template),
      },
    ]);
  }

  function openMenu(template: Template) {
    setMenu({
      title: template.name,
      items: [
        {
          symbol: 'pencil',
          label: t('editor:template_form.edit_title'),
          onPress: () => setForm({ kind: 'edit', template }),
        },
        {
          symbol: 'trash',
          hue: 'danger',
          label: t('settings:templates_section.delete'),
          onPress: () => confirmDelete(template),
        },
      ],
    });
  }

  return (
    <View style={styles.screen}>
      <Stack.Screen
        options={{
          title: t('settings:categories.templates.label'),
          unstable_headerRightItems: () => [
            {
              type: 'custom',
              // iOS 26 would draw its glass disc behind the button.
              hidesSharedBackground: true,
              element: (
                <IconButton
                  testID="new-template-button"
                  symbol="plus"
                  accessibilityLabel={t('settings:templates_section.new')}
                  onPress={() => setForm({ kind: 'new' })}
                />
              ),
            },
          ],
        }}
      />
      <ScrollView contentContainerStyle={styles.content}>
        <ErrorText message={list.error || changeFailed ? t('mobile.error') : null} />
        {list.loading && list.templates.length === 0 ? (
          <FadeIn visible={showSpinner} />
        ) : (
          <>
            <SectionHeader
              title={t('settings:templates_section.custom_heading')}
              symbol="doc.text.fill"
            />
            <Card>
              {custom.length === 0 ? (
                <EmptyState
                  testID="templates-empty"
                  symbol="doc.text"
                  title={t('settings:templates_section.empty')}
                />
              ) : (
                custom.map((tpl, index) => (
                  <ListRow
                    key={tpl.id}
                    testID={`template-row-${index}`}
                    symbol={templateSymbol(tpl)}
                    label={tpl.name}
                    named
                    hint={tpl.description ?? undefined}
                    clamped
                    accessibilityActions={[
                      { name: 'delete', label: t('settings:templates_section.delete') },
                    ]}
                    onAccessibilityAction={(event) => {
                      if (event.nativeEvent.actionName === 'delete') confirmDelete(tpl);
                    }}
                    trailing={
                      <IconButton
                        symbol="ellipsis"
                        size={40}
                        accessibilityLabel={t('editor:pills.more_aria')}
                        onPress={() => openMenu(tpl)}
                      />
                    }
                    onPress={() => setForm({ kind: 'edit', template: tpl })}
                    onLongPress={() => openMenu(tpl)}
                  />
                ))
              )}
            </Card>
            <SectionHeader
              title={t('settings:templates_section.builtin_heading')}
              symbol="sparkles"
            />
            <Card>
              {builtIns.map((tpl) => {
                const { label, description } = templateLabel(tpl);
                return (
                  <ListRow
                    key={tpl.id}
                    symbol={templateSymbol(tpl)}
                    label={label}
                    named
                    hint={description ?? undefined}
                    clamped
                  />
                );
              })}
            </Card>
          </>
        )}
      </ScrollView>
      <MenuSheet testID="template-menu" menu={menu} onClose={() => setMenu(null)} />
      <TemplateForm
        target={form}
        create={list.createTemplate}
        update={list.updateTemplate}
        onClose={() => setForm({ kind: 'closed' })}
      />
    </View>
  );
}

type SaveResult = Template | MemloreErrorCode;

/** desktop TemplateForm: a name (required) and a description. */
function TemplateForm(props: {
  target: FormTarget;
  create: (name: string, description: string) => Promise<SaveResult>;
  update: (id: string, name: string, description: string) => Promise<SaveResult>;
  onClose: () => void;
}) {
  const { target } = props;
  // Its texts stay while the sheet fades away.
  const shown = useRef(target);
  if (target.kind !== 'closed') shown.current = target;
  const editing = shown.current.kind === 'edit' ? shown.current.template : null;
  const [name, setName] = useState('');
  const [description, setDescription] = useState('');
  const [error, setError] = useState<string | null>(null);
  // Of submits: an error that stays the same is spoken again.
  const [attempt, setAttempt] = useState(0);
  const [saving, setSaving] = useState(false);

  // Each opening starts from the template being edited, or empty. The error goes on the way
  // out too: left until the next opening, it would be spoken there before this effect clears it.
  useEffect(() => {
    if (target.kind === 'closed') {
      setError(null);
      return;
    }
    setName(editing?.name ?? '');
    setDescription(editing?.description ?? '');
    setError(null);
    setSaving(false);
  }, [target]);

  async function save() {
    if (saving) return;
    setAttempt((n) => n + 1);
    if (!name.trim()) {
      setError(t('editor:template_form.name_required'));
      return;
    }
    // Cleared first: the new attempt would speak the old error while the save runs.
    setError(null);
    setSaving(true);
    const result = editing
      ? await props.update(editing.id, name, description)
      : await props.create(name, description);
    setSaving(false);
    if (typeof result !== 'string' || result === 'ERR_LOCKED' || result === 'ERR_NOT_FOUND') {
      // Saved; or locked (the unlock screen covers it); or gone (the list reloaded).
      props.onClose();
    } else if (result === 'ERR_FORMAT') {
      setError(t('editor:template_form.name_required'));
    } else {
      setError(t('mobile.error'));
    }
  }

  return (
    <Sheet
      testID="template-form"
      visible={target.kind !== 'closed'}
      title={
        editing ? t('editor:template_form.edit_title') : t('editor:template_form.create_title')
      }
      left={{ label: t('editor:template_form.cancel'), disabled: saving, onPress: props.onClose }}
      onClose={props.onClose}
      locked
      tall
    >
      <FormCard>
        <View style={styles.field}>
          <Text style={styles.label}>{t('editor:template_form.name_label')}</Text>
          <TextField
            testID="template-name-input"
            value={name}
            onChangeText={(value) => {
              setName(value);
              setError(null);
            }}
            placeholder={t('editor:template_form.name_placeholder')}
            accessibilityLabel={t('editor:template_form.name_label')}
            autoFocus
            returnKeyType="next"
          />
        </View>
        <View style={styles.field}>
          <Text style={styles.label}>{t('editor:template_form.description_label')}</Text>
          <TextField
            testID="template-description-input"
            value={description}
            onChangeText={setDescription}
            placeholder={t('editor:template_form.description_placeholder')}
            accessibilityLabel={t('editor:template_form.description_label')}
            multiline
          />
        </View>
        <ActionButton
          testID="template-save-button"
          size="lg"
          label={editing ? t('editor:template_form.save') : t('editor:template_form.create')}
          disabled={saving}
          onPress={() => void save()}
        />
        <FormError message={error} attempt={attempt} />
      </FormCard>
    </Sheet>
  );
}

const styles = StyleSheet.create((theme, rt) => ({
  screen: {
    flex: 1,
  },
  content: {
    paddingBottom: rt.insets.bottom + theme.space(6),
    paddingHorizontal: theme.layout.gutter,
  },
  field: {
    gap: theme.space(1.5),
  },
  label: {
    ...theme.type.label,
    color: theme.colors.fg,
  },
}));
