import type { ExpoConfig } from 'expo/config';

import tokens from './src/theme/tokens.generated.json';

// The single app config (the template's app.json is folded in here).
// Store compliance: docs/mobile/adr-0001-mobile-architecture.md, section 7.

// Google Drive sign-in (iOS OAuth client, PKCE, no client secret). The client
// ID comes from MEMLORE_GOOGLE_IOS_CLIENT_ID in `mobile/.env.local` (gitignored)
// and is never written in a tracked file. It lands in Info.plist as
// `MemloreGoogleIosClientId`: native hands it to the engine at start
// (`configureDrive`), and Rust builds the auth URL and the reversed-client-ID
// redirect. That reversed form is the URL scheme the auth session returns to.
// `ios.scheme` merges into the same CFBundleURLTypes entry as `scheme`; setting
// `ios.infoPlist.CFBundleURLTypes` instead would make Expo drop `memlore` and
// `app.memlore.mobile`. Without the variable: no Info.plist key, no scheme, and
// Drive sign-in reports "not configured".
const googleIosClientMatch = /^([a-z0-9-]+)\.apps\.googleusercontent\.com$/i.exec(
  process.env.MEMLORE_GOOGLE_IOS_CLIENT_ID ?? '',
);
const googleIosClientId = googleIosClientMatch?.[0];
const googleIosScheme = googleIosClientMatch
  ? `com.googleusercontent.apps.${googleIosClientMatch[1]}`
  : undefined;

const config: ExpoConfig = {
  name: 'Memlore',
  slug: 'memlore',
  version: '0.1.0',
  orientation: 'portrait',
  icon: './assets/images/icon.png',
  scheme: 'memlore',
  userInterfaceStyle: 'dark',
  ios: {
    icon: './assets/memlore.icon',
    bundleIdentifier: 'app.memlore.mobile',
    // iPad layout is a roadmap item.
    supportsTablet: false,
    // ITSAppUsesNonExemptEncryption=YES: the vault uses AES-256-GCM and Argon2id.
    config: { usesNonExemptEncryption: true },
    // Each reason is backed by evidence in the ADR's "Privacy manifest evidence".
    privacyManifests: {
      NSPrivacyTracking: false,
      NSPrivacyTrackingDomains: [],
      NSPrivacyCollectedDataTypes: [],
      NSPrivacyAccessedAPITypes: [
        {
          NSPrivacyAccessedAPIType: 'NSPrivacyAccessedAPICategoryUserDefaults',
          NSPrivacyAccessedAPITypeReasons: ['CA92.1'],
        },
        {
          NSPrivacyAccessedAPIType: 'NSPrivacyAccessedAPICategoryFileTimestamp',
          // 3B52.1: text folders the user picks for an import date an entry by the file's modification time.
          NSPrivacyAccessedAPITypeReasons: ['C617.1', '3B52.1'],
        },
        {
          NSPrivacyAccessedAPIType: 'NSPrivacyAccessedAPICategorySystemBootTime',
          NSPrivacyAccessedAPITypeReasons: ['35F9.1'],
        },
        {
          NSPrivacyAccessedAPIType: 'NSPrivacyAccessedAPICategoryDiskSpace',
          NSPrivacyAccessedAPITypeReasons: ['E174.1'],
        },
      ],
    },
    // Purpose strings: each feature plan adds its own. English here; Vietnamese
    // through `locales` below (vi.lproj/InfoPlist.strings).
    infoPlist: {
      NSFaceIDUsageDescription:
        'Memlore uses Face ID to unlock your journal. You can always use your password instead.',
      // M4a: "Save Image" / "Save Video" in the media viewer's share sheet. Without it iOS ends the app there.
      NSPhotoLibraryAddUsageDescription:
        'Memlore saves a photo or video to your library only when you choose Save in the share sheet.',
      // M4a: the camera option of the attach button.
      NSCameraUsageDescription:
        'Memlore uses the camera to add a photo or video to your journal entry.',
      // M4b: voice memos, dictation and the sound of a filmed video.
      NSMicrophoneUsageDescription:
        'Memlore uses the microphone only while you record audio, dictate or film a video for your journal.',
      NSSpeechRecognitionUsageDescription:
        'Memlore turns your speech into text on this phone. Nothing you say is sent anywhere.',
      // M2c iCloud background prefetch (docs/plans/2026-11-05-mobile-m2c-background-prefetch/); removing both keys turns it off.
      UIBackgroundModes: ['fetch', 'processing'],
      BGTaskSchedulerPermittedIdentifiers: [
        'app.memlore.mobile.sync-refresh',
        'app.memlore.mobile.sync-processing',
      ],
      ...(googleIosClientId ? { MemloreGoogleIosClientId: googleIosClientId } : {}),
    },
    ...(googleIosScheme ? { scheme: [googleIosScheme] } : {}),
  },
  android: {
    package: 'app.memlore.mobile',
    adaptiveIcon: {
      backgroundColor: '#E6F4FE',
      foregroundImage: './assets/images/android-icon-foreground.png',
      backgroundImage: './assets/images/android-icon-background.png',
      monochromeImage: './assets/images/android-icon-monochrome.png',
    },
    predictiveBackGestureEnabled: false,
  },
  // Localised Info.plist strings; keys under `ios` stay out of Android.
  locales: { vi: './locales/vi.json' },
  web: {
    output: 'server',
    favicon: './assets/images/favicon.png',
  },
  plugins: [
    'expo-router',
    [
      'expo-splash-screen',
      {
        // Clay's `app` colour, from the design tokens.
        backgroundColor: tokens.themes.clayDark.colors.app,
        // The picture the unlock screen opens with (`ui/BrandHeader`).
        image: './assets/images/mascot.png',
        imageWidth: 120,
      },
    ],
    [
      'expo-font',
      {
        // Embedded at build time; `theme.type` (src/theme/unistyles.ts) picks a
        // face by family name and weight.
        ios: {
          fonts: [
            './node_modules/@expo-google-fonts/baloo-2/400Regular/Baloo2_400Regular.ttf',
            './node_modules/@expo-google-fonts/baloo-2/500Medium/Baloo2_500Medium.ttf',
            './node_modules/@expo-google-fonts/baloo-2/600SemiBold/Baloo2_600SemiBold.ttf',
            './node_modules/@expo-google-fonts/baloo-2/700Bold/Baloo2_700Bold.ttf',
            './node_modules/@expo-google-fonts/geist/400Regular/Geist_400Regular.ttf',
            './node_modules/@expo-google-fonts/geist/500Medium/Geist_500Medium.ttf',
            './node_modules/@expo-google-fonts/geist/600SemiBold/Geist_600SemiBold.ttf',
            './node_modules/@expo-google-fonts/geist/700Bold/Geist_700Bold.ttf',
            './node_modules/@expo-google-fonts/fraunces/600SemiBold/Fraunces_600SemiBold.ttf',
            './node_modules/@expo-google-fonts/fraunces/700Bold/Fraunces_700Bold.ttf',
            './node_modules/@expo-google-fonts/nunito/400Regular/Nunito_400Regular.ttf',
            './node_modules/@expo-google-fonts/nunito/400Regular_Italic/Nunito_400Regular_Italic.ttf',
            './node_modules/@expo-google-fonts/nunito/700Bold/Nunito_700Bold.ttf',
            './node_modules/@expo-google-fonts/nunito/700Bold_Italic/Nunito_700Bold_Italic.ttf',
          ],
        },
      },
    ],
    [
      'expo-build-properties',
      {
        // At or above the SDK 58 floor (ExpoModulesCore requires 16.4); matches
        // IPHONEOS_DEPLOYMENT_TARGET in scripts/mobile-core-ios.sh.
        ios: { deploymentTarget: '17.0' },
        android: { targetSdkVersion: 36, minSdkVersion: 26 },
      },
    ],
  ],
  experiments: {
    typedRoutes: true,
    reactCompiler: true,
  },
};

export default config;
