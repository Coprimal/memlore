import { useState } from 'react';
import { View } from 'react-native';

import { ActionButton } from '@/src/components/ActionButton';
import { ExportSheet } from '@/src/components/ExportSheet';
import { ImportSheet } from '@/src/components/ImportSheet';
import { RecoverySheetSheet } from '@/src/components/RecoverySheetSheet';
import { Card } from '@/src/components/ui/Card';
import { CardSection } from '@/src/components/ui/CardSection';
import { ListRow } from '@/src/components/ui/ListRow';
import { SectionHeader } from '@/src/components/ui/SectionHeader';
import { useTransfer } from '@/src/hooks/useTransfer';
import { t } from '@/src/i18n';

/**
 * Settings > Import and export: the export, the import and the recovery sheet, each in a sheet of
 * its own, and what an import that a lock interrupted had added. The same in every lock view.
 */
export function TransferPanel() {
  const { interruptedImport, dismissInterruptedImport } = useTransfer();
  const [exporting, setExporting] = useState(false);
  const [importing, setImporting] = useState(false);
  const [makingSheet, setMakingSheet] = useState(false);

  return (
    <View testID="transfer-panel">
      <SectionHeader title={t('mobile.transfer.group')} symbol="arrow.up.arrow.down" />
      <Card>
        <ListRow
          testID="export-row"
          symbol="square.and.arrow.up"
          label={t('mobile.transfer.export_row')}
          hint={t('mobile.transfer.export_hint')}
          onPress={() => setExporting(true)}
        />
        <ListRow
          testID="import-row"
          symbol="square.and.arrow.down"
          label={t('mobile.transfer.import_row')}
          hint={t('mobile.transfer.import_hint')}
          onPress={() => setImporting(true)}
        />
        <ListRow
          testID="recovery-sheet-row"
          symbol="qrcode"
          hue="accent"
          // The hue of the other rows about the keys (`SecurityPanel`).
          label={t('mobile.transfer.sheet_row')}
          hint={t('mobile.transfer.sheet_hint')}
          onPress={() => setMakingSheet(true)}
        />
        {/* 0 is a count too. */}
        {interruptedImport !== null ? (
          <CardSection
            testID="import-interrupted"
            afterRow
            warning={t('mobile.transfer.import_interrupted', { count: interruptedImport })}
          >
            <ActionButton
              testID="import-interrupted-dismiss"
              variant="secondary"
              label={t('settings:security.devices.remove_outcome_dismiss')}
              onPress={dismissInterruptedImport}
            />
          </CardSection>
        ) : null}
      </Card>
      <ExportSheet visible={exporting} onClose={() => setExporting(false)} />
      <ImportSheet visible={importing} onClose={() => setImporting(false)} />
      <RecoverySheetSheet visible={makingSheet} onClose={() => setMakingSheet(false)} />
    </View>
  );
}
