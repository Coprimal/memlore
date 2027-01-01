import { useEffect, useState } from 'react'
import { getBundleType } from '../lib/tauri'

/** Whether this is the AppImage: `false` for every other package and while asking. */
export function useIsAppImage(): boolean {
  const [isAppImage, setIsAppImage] = useState(false)
  useEffect(() => {
    getBundleType()
      .then((type) => setIsAppImage(type === 'appimage'))
      .catch((err) => console.warn('[useIsAppImage] could not read the package type:', err))
  }, [])
  return isAppImage
}
