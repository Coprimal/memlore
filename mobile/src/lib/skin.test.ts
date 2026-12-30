import { describe, expect, it } from 'vitest';

import { coerceSkin } from './skin';

describe('coerceSkin', () => {
  it.each([
    [undefined, 'clay'],
    [null, 'clay'],
    ['', 'clay'],
    ['Clean', 'clay'],
    ['Onyx', 'clay'],
    ['lumen', 'clay'],
    [1, 'clay'],
    [true, 'clay'],
    [{ skin: 'clean' }, 'clay'],
    [['clean'], 'clay'],
    ['clay', 'clay'],
    ['clean', 'clean'],
    ['signature', 'signature'],
    ['onyx', 'onyx'],
  ])('reads %j as %s', (stored, skin) => {
    expect(coerceSkin(stored)).toBe(skin);
  });
});
