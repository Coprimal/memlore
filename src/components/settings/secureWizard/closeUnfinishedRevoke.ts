import { useRotationResumeStore } from '../../../hooks/useRotationResume'
import { useSecureWizardStore } from '../../../stores/secureWizardStore'

/**
 * Every way out of a revoke that may be half done: close the wizard and open
 * the resume dialog. With an open rotation job that dialog finishes it; without
 * one, `resume_rotation` returns before it reads the cloud and the dialog closes.
 */
export function closeUnfinishedRevoke(): void {
  useSecureWizardStore.getState().close()
  useRotationResumeStore.getState().setResumeRequired({ state: 'unknown', is_revoke: true })
}
