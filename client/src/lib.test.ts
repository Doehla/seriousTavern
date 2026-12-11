import { describe, expect, it } from 'vitest';

import { appName } from './lib';

describe('appName', () => {
  it('returns the product name', () => {
    expect(appName()).toBe('Serious Tavern');
  });
});
