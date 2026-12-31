import { afterEach, describe, expect, it } from 'vitest'
import { Editor } from '@tiptap/core'
import { Slice } from '@tiptap/pm/model'
import { buildSharedExtensions } from '../components/editor/sharedExtensions'
import { dropsPicture, pictureSource, type PasteFacts } from './pastedPicture'

let editor: Editor | undefined
afterEach(() => editor?.destroy())

function sliceOf(html: string): Slice {
  if (!html) return Slice.empty
  editor = new Editor({ extensions: buildSharedExtensions(), content: html })
  return editor.state.doc.slice(0, editor.state.doc.content.size)
}

const paste = (facts: Partial<PasteFacts>, pasted = ''): PasteFacts => ({
  isLinux: true,
  pictureItems: 0,
  types: [],
  text: '',
  html: '',
  captured: false,
  slice: sliceOf(pasted),
  ...facts,
})

const WEB = '<img src="https://example.com/cat.png" alt="cat">'
const BLOB = '<img src="blob:tauri://localhost/1">'

describe('pictureSource', () => {
  // The events are the ones WebKitGTK 2.50 gave a page in the Linux build VM.
  it.each<[string, PasteFacts, string]>([
    ['a screenshot, first look', paste({}), 'native'],
    ['a screenshot, as the engine pastes it', paste({ captured: true }, BLOB), 'clipboard'],
    ['a HEIC, which the engine cannot draw', paste({ captured: true }), 'clipboard'],
    ['copied files', paste({ captured: true, types: ['text/uri-list'] }, '/a.jpg'), 'clipboard'],
    ['a picture copied in a browser', paste({ html: WEB }, WEB), 'clipboard'],
    ['the same with only an embedded picture', paste({ html: '<img src="data:x">' }), 'clipboard'],
    ['text', paste({ text: 'Hello' }, '<p>Hello</p>'), 'default'],
    ['text with a picture', paste({ html: WEB }, `<p>Hello</p>${WEB}`), 'default'],
    [
      'a picture copied in Memlore',
      paste({ html: WEB }, '<img src="asset://localhost/a.png" data-media-id="m1">'),
      'default',
    ],
    ['macOS or Windows, picture item', paste({ isLinux: false, pictureItems: 1 }), 'items'],
    ['macOS or Windows, web picture', paste({ isLinux: false, html: WEB }, WEB), 'default'],
    ['macOS or Windows, nothing', paste({ isLinux: false }), 'default'],
  ])('%s', (_name, facts, expected) => {
    expect(pictureSource(facts)).toBe(expected)
  })
})

it.each([
  ['<p>a</p><img alt="x" src="data:image/png;base64,AA">', true],
  ['<img alt="x"><p>a</p>', true],
  [WEB, false],
  [`<img alt="a > b" src='https://example.com/cat.png'/>`, false],
  ['<p>a</p>', false],
])('dropsPicture(%s) is %s', (html, expected) => {
  expect(dropsPicture(html)).toBe(expected)
})
