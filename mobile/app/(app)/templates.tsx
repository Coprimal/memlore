import { Stack } from 'expo-router';
import { useEffect, useState } from 'react';
import { ActionSheetIOS, Alert, Modal, ScrollView, Text, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import type { MemloreErrorCode, Template } from '@/modules/memlore-core';
import { ErrorText } from '@/src/components/ErrorText';
import { templateLabel } from '@/src/components/TemplatePicker';
import { Card } from '@/src/components/ui/Card';
import { EmptyState } from '@/src/components/ui/EmptyState';
import { FadeIn } from '@/src/components/ui/FadeIn';
import { IconButton } from '@/src/components/ui/IconButton';
import { ListRow } from '@/src/components/ui/ListRow';
import { SectionHeader } from '@/src/components/ui/SectionHeader';
import { SheetHeader } from '@/src/components/ui/SheetHeader';
import { TextField } from '@/src/components/ui/TextField';
import { useDelayed } from '@/src/hooks/useDelayed';
import { useTemplates } from '@/src/hooks/useTemplates';
import { t } from '@/src/i18n';

/** The form sheet: closed, a new template, or the custom template being edited. */
type FormTarget = { kind: 'closed' } | { kind: 'new' } | { kind: 'edit'; template: Template };

/**
 * Settings > Templates (desktop TemplatesSettings): the user's own, then the
 * built-ins, read-only. A tap on a custom template edits its name and
 * description, a long press deletes it after a confirmation. Content is never
 * edited here: saving stores none (desktop's form does the same).
 */
export default function TemplatesScreen() {
  const list = useTemplates();
  const [form, setForm] = useState<FormTarget>({ kind: 'closed' });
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
    ActionSheetIOS.showActionSheetWithOptions(
      {
        title: template.name,
        options: [
          t('settings:templates_section.delete'),
          t('settings:templates_section.cancel'),
        ],
        destructiveButtonIndex: 0,
        cancelButtonIndex: 1,
      },
      (index) => {
        if (index === 0) confirmDelete(template);
      },
    );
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
            <SectionHeader title={t('settings:templates_section.custom_heading')} />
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
                    label={tpl.name}
                    hint={tpl.description ?? undefined}
                    clamped
                    first={index === 0}
                    accessibilityActions={[
                      { name: 'delete', label: t('settings:templates_section.delete') },
                    ]}
                    onAccessibilityAction={(event) => {
                      if (event.nativeEvent.actionName === 'delete') confirmDelete(tpl);
                    }}
                    onPress={() => setForm({ kind: 'edit', template: tpl })}
                    onLongPress={() => openMenu(tpl)}
                  />
                ))
              )}
            </Card>
            <SectionHeader title={t('settings:templates_section.builtin_heading')} />
            <Card>
              {builtIns.map((tpl, index) => {
                const { label, description } = templateLabel(tpl);
                return (
                  <ListRow
                    key={tpl.id}
                    label={label}
                    hint={description ?? undefined}
                    clamped
                    first={index === 0}
                  />
                );
              })}
            </Card>
          </>
        )}
      </ScrollView>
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

/** desktop TemplateForm: a name (required) and a description, in a page sheet. */
function TemplateForm(props: {
  target: FormTarget;
  create: (name: string, description: string) => Promise<SaveResult>;
  update: (id: string, name: string, description: string) => Promise<SaveResult>;
  onClose: () => void;
}) {
  const { target } = props;
  const editing = target.kind === 'edit' ? target.template : null;
  const [name, setName] = useState('');
  const [description, setDescription] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  // Each opening starts from the template being edited, or empty.
  useEffect(() => {
    if (target.kind === 'closed') return;
    setName(editing?.name ?? '');
    setDescription(editing?.description ?? '');
    setError(null);
    setSaving(false);
  }, [target]);

  async function save() {
    if (saving) return;
    if (!name.trim()) {
      setError(t('editor:template_form.name_required'));
      return;
    }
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
    <Modal
      visible={target.kind !== 'closed'}
      animationType="slide"
      presentationStyle="pageSheet"
      onRequestClose={props.onClose}
    >
      <View testID="template-form" style={styles.sheet}>
        <SheetHeader
          title={
            editing ? t('editor:template_form.edit_title') : t('editor:template_form.create_title')
          }
          left={{ label: t('editor:template_form.cancel'), onPress: props.onClose }}
          right={{
            testID: 'template-save-button',
            label: editing ? t('editor:template_form.save') : t('editor:template_form.create'),
            disabled: saving,
            onPress: () => void save(),
          }}
        />
        <ScrollView contentContainerStyle={styles.form} keyboardShouldPersistTaps="handled">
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
          <ErrorText message={error} />
          <Text style={[styles.label, styles.nextLabel]}>
            {t('editor:template_form.description_label')}
          </Text>
          <TextField
            testID="template-description-input"
            value={description}
            onChangeText={setDescription}
            placeholder={t('editor:template_form.description_placeholder')}
            accessibilityLabel={t('editor:template_form.description_label')}
            multiline
          />
        </ScrollView>
      </View>
    </Modal>
  );
}

const styles = StyleSheet.create((theme, rt) => ({
  screen: {
    flex: 1,
  },
  content: {
    paddingTop: theme.space(1),
    paddingBottom: rt.insets.bottom + theme.space(6),
    paddingHorizontal: theme.space(5),
  },
  sheet: {
    flex: 1,
    backgroundColor: theme.colors.panel1,
  },
  form: {
    gap: theme.space(2),
    paddingTop: theme.space(2),
    paddingHorizontal: theme.space(5),
  },
  label: {
    ...theme.type.label,
    color: theme.colors.fgSecondary,
  },
  nextLabel: {
    marginTop: theme.space(3),
  },
}));
