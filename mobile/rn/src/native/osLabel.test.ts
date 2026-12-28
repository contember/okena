import { Platform } from 'react-native';
import { osLabel } from './osLabel';

describe('osLabel', () => {
  const original = Object.getOwnPropertyDescriptors(Platform);
  afterEach(() => Object.defineProperties(Platform, original));

  function pretend(platform: object) {
    for (const [key, value] of Object.entries(platform)) {
      Object.defineProperty(Platform, key, { value, configurable: true });
    }
  }

  it('names the Android version, not the API level', () => {
    pretend({ OS: 'android', Version: 35, constants: { Release: '15' } });
    expect(osLabel()).toBe('Android 15');
  });

  it('tells an iPad from an iPhone', () => {
    pretend({ OS: 'ios', Version: '26.1', isPad: false });
    expect(osLabel()).toBe('iOS 26.1');
    pretend({ isPad: true });
    expect(osLabel()).toBe('iPadOS 26.1');
  });
});
