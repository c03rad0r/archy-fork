export const IMMICH_ANDROID_DOWNLOAD = 'https://get.immich.app/android'

const STEP_IDS = new Set([
  'install-immich-android',
  'create-immich-account',
  'connect-immich-android',
  'connect-immich-cloud',
  'enable-immich-android-backup',
  'verify-immich-asset',
])

export const isImmichBackupStep = (id: string) => STEP_IDS.has(id)

export const isPhotoOrVideo = (mime: string | null): boolean =>
  !!mime && (mime.startsWith('image/') || mime.startsWith('video/'))
