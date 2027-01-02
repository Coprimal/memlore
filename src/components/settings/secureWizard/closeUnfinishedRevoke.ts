import { useRotationResumeStore } from '../../../hooks/useRotationResume'
import { useSecureWizardStore } from '../../../stores/secureWizardStore'

/**
 * Every way out of a revoke that may be half done, and of a rotation or password
 * change refused because a rotation is unfinished: close the wizard and open the resume
 * dialog. With an open rotation job that dialog finishes it; without one,
 * `resume_rotation` returns before it reads the cloud and the dialog closes.
 * The kind of the job is not known here, so the words are optional there until
 * the backend asks for them: only a revoke job needs them, and a user whose
 * interrupted word reset never showed the new words has none to type.
 */
export function closeUnfinishedRevoke(): void {
  useSecureWizardStore.getState().close()
  useRotationResumeStore.getState().setResumeRequired({ state: 'unknown', is_revoke: null })
}
