import type { SFSymbol } from 'expo-symbols';
import { useEffect, useMemo } from 'react';

import { isPredefinedSlug } from '@/editor/templateBody';
import type { Template } from '@/modules/memlore-core';
import { ErrorText } from '@/src/components/ErrorText';
import { Card } from '@/src/components/ui/Card';
import { ListRow } from '@/src/components/ui/ListRow';
import { Sheet } from '@/src/components/ui/Sheet';
import { useTemplateOptions } from '@/src/hooks/useTemplates';
import { t } from '@/src/i18n';

type Props = {
  visible: boolean;
  /** A row was tapped; the picker stays open until the caller hides it. */
  onSelect: (template: Template) => void;
  /** Done, or a tap beside the sheet. */
  onClose: () => void;
};

/** A built-in's name and description come from the editor strings (its `name` is a slug). */
export function templateLabel(template: Template): { label: string; description: string | null } {
  if (template.isPredefined && isPredefinedSlug(template.name)) {
    return {
      label: t(`editor:templates.${template.name}.label`),
      description: t(`editor:templates.${template.name}.description`),
    };
  }
  return { label: template.name, description: template.description };
}

/** Of a template's disc: a built-in's own, else a page. */
export function templateSymbol(template: Template): SFSymbol {
  if (template.isPredefined) {
    if (template.name === 'blank') return 'doc';
    if (template.name === 'daily-reflection') return 'sun.max.fill';
    if (template.name === 'morning-pages') return 'cup.and.saucer.fill';
  }
  return 'doc.text';
}

/**
 * A sheet listing the templates for a new entry: the built-ins by their
 * order, then the user's own. The list reloads each time the sheet opens.
 */
export function TemplatePicker(props: Props) {
  const { templates, error, load } = useTemplateOptions();

  // Only when the sheet opens: it stays mounted while the tab is focused.
  useEffect(() => {
    if (props.visible) void load();
  }, [props.visible, load]);

  const options = useMemo(
    () => [
      ...templates.filter((tpl) => tpl.isPredefined).sort((a, b) => a.sortOrder - b.sortOrder),
      ...templates.filter((tpl) => !tpl.isPredefined),
    ],
    [templates],
  );

  return (
    <Sheet
      testID="template-picker"
      visible={props.visible}
      title={t('editor:templates.modal_title')}
      right={{ label: t('mobile.done'), onPress: props.onClose }}
      onClose={props.onClose}
    >
      <ErrorText message={error ? t('mobile.error') : null} />
      {options.length > 0 ? (
        <Card>
          {options.map((tpl, index) => {
            const { label, description } = templateLabel(tpl);
            return (
              <ListRow
                key={tpl.id}
                testID={`template-option-${index}`}
                symbol={templateSymbol(tpl)}
                label={label}
                named
                hint={description ?? undefined}
                clamped
                first={index === 0}
                // An option, but a tap uses it at once: none is ever the current one.
                checked={false}
                onPress={() => props.onSelect(tpl)}
              />
            );
          })}
        </Card>
      ) : null}
    </Sheet>
  );
}
