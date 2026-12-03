import { useState } from 'react'
import { MapPin, X } from 'lucide-react'
import { useTranslation } from 'react-i18next'
import { createLocationAlias, updateLocationAlias } from '../../lib/tauri'
import { buildLocationAliasDraft, suggestionFromStoredLocation } from '../../lib/locationCoords'
import type { GeocodeSuggestion } from '../../types/geocoding'
import type { LocationAlias } from '../../types/location'
import { LocationAliasCreateForm } from '../common/LocationAliasCreateForm'
import { Button } from '../common/Button'
import { cn } from '../../lib/cn'

interface AddLocationPopupProps {
  /** Edit this saved location instead of adding a new one. */
  alias?: LocationAlias
  onSave: (saved: LocationAlias) => void
  onClose: () => void
}

export function AddLocationPopup({ alias, onSave, onClose }: AddLocationPopupProps) {
  const { t } = useTranslation('settings')

  const [label, setLabel] = useState(alias?.label ?? '')
  const [query, setQuery] = useState(alias?.address ?? '')
  // The stored place counts as picked, so saving a label-only edit keeps its
  // coordinates.
  const [selectedSuggestion, setSelectedSuggestion] = useState<GeocodeSuggestion | null>(() =>
    alias
      ? suggestionFromStoredLocation(alias.label, alias.address, alias.latitude, alias.longitude)
      : null,
  )
  const [isSaving, setIsSaving] = useState(false)
  const [error, setError] = useState<string | null>(null)

  async function handleSave() {
    const draft = buildLocationAliasDraft({ label, query, selectedSuggestion })
    if (!draft) {
      setError(t('location.savedLocationsSection.addPopup.validationError'))
      return
    }

    setIsSaving(true)
    setError(null)
    try {
      const saved = alias
        ? await updateLocationAlias(
            alias.id,
            draft.label,
            draft.address,
            draft.latitude,
            draft.longitude,
            // Omitted, the backend resets the radius to its 100 m default.
            alias.radius_meters,
          )
        : await createLocationAlias(draft.label, draft.address, draft.latitude, draft.longitude)
      onSave(saved)
    } catch {
      setError(t('location.savedLocationsSection.addPopup.saveError'))
    } finally {
      setIsSaving(false)
    }
  }

  const title = alias
    ? t('location.savedLocationsSection.addPopup.editTitle')
    : t('location.savedLocationsSection.addPopup.title')

  return (
    <div
      className={cn(
        'border-border-default bg-elevated w-72 rounded-2xl border p-4 shadow-lg',
        'flex flex-col gap-3',
      )}
      role="dialog"
      aria-label={title}
    >
      <div className="flex items-center justify-between">
        <span className="text-fg text-sm font-semibold">{title}</span>
        <button
          type="button"
          onClick={onClose}
          aria-label={t('location.savedLocationsSection.addPopup.close')}
          className={cn(
            'text-fg-muted hover:text-fg',
            'outline-none',
            'transition-colors duration-(--motion-duration-fast)',
          )}
        >
          <X className="size-4" strokeWidth={1.75} />
        </button>
      </div>

      <LocationAliasCreateForm
        idPrefix={alias ? `edit-loc-${alias.id}` : 'add-loc'}
        label={label}
        query={query}
        selectedSuggestion={selectedSuggestion}
        onLabelChange={setLabel}
        onQueryChange={setQuery}
        onSuggestionChange={setSelectedSuggestion}
        error={error}
        disabled={isSaving}
        onEscapeWhenIdle={onClose}
      />

      <div className="flex gap-2">
        <Button
          variant="primary"
          size="sm"
          onClick={() => void handleSave()}
          disabled={isSaving}
          className="flex-1 justify-center"
          icon={<MapPin className="size-3.5" />}
        >
          {t('location.savedLocationsSection.addPopup.save')}
        </Button>
        <Button
          variant="secondary"
          size="sm"
          onClick={onClose}
          disabled={isSaving}
          className="flex-1 justify-center"
        >
          {t('location.savedLocationsSection.addPopup.cancel')}
        </Button>
      </div>
    </div>
  )
}
