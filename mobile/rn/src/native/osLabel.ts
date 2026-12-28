import { Platform } from 'react-native';

/** System name and version, e.g. `Android 15`, for the server's device list. */
export function osLabel(): string {
  switch (Platform.OS) {
    case 'android':
      // `Platform.Version` is the API level here, not the Android version.
      return `Android ${Platform.constants.Release}`;
    case 'ios':
      return `${Platform.isPad ? 'iPadOS' : 'iOS'} ${Platform.Version}`;
    default:
      return Platform.OS;
  }
}
