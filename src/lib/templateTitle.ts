import type { Template } from '../types/template'

/**
 * The title an entry gets when `template` is applied to it, or null to leave
 * the title alone. A built-in template stores its slug in `name`; the name
 * people see comes from i18n, as in the TemplatePicker.
 */
export function titleForTemplate(
  currentTitle: string,
  template: Template,
  t: (key: string, options: { defaultValue: string }) => string,
): string | null {
  if (currentTitle.trim()) return null
  // "Blank" is not a title anyone wants.
  if (template.is_predefined && template.name === 'blank') return null
  const title = template.is_predefined
    ? t(`templates.${template.name}.label`, { defaultValue: '' })
    : template.name
  return title || null
}
