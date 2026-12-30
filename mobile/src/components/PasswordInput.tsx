import { TextField } from '@/src/components/ui/TextField';

/** Every password field of the app; its placeholder is also its label. */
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
      // No iCloud Keychain prompts: these passwords never go to the OS.
      autoComplete="off"
      textContentType="none"
    />
  );
}
