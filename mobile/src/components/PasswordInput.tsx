import { TextField } from '@/src/components/ui/TextField';

/** A password field of the vault and onboarding screens; its placeholder is also its label. */
export function PasswordInput(props: {
  testID: string;
  placeholder: string;
  value: string;
  onChangeText: (text: string) => void;
  autoFocus?: boolean;
  onSubmitEditing?: () => void;
}) {
  return (
    <TextField
      {...props}
      accessibilityLabel={props.placeholder}
      secureTextEntry
      autoCapitalize="none"
      autoCorrect={false}
      // No iCloud Keychain prompts: the vault password never goes to the OS.
      autoComplete="off"
      textContentType="none"
    />
  );
}
