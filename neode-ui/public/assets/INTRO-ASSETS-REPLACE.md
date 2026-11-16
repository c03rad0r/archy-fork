# Intro media

Login, onboarding, splash and preloading share `src/utils/introVideo.ts`.
Update that definition when replacing media so a fresh remote browser and the
kiosk cannot select different clips. The old `video-intro.mp4` is retired.

Current video: `video/video-intro-original-360-4k.mp4`, 3840×2160 H.264,
8-bit yuv420p, silent, MP4 faststart. Poster: `img/bg-intro-original-loop.webp`.
Source: demo UX PR `844de486`, revision `6a6d6266c5a5fc7a35bac67907f861e88bf7c999`.
Its HEVC Main 10 master did not play in our browser check. The served copy was
converted at the same resolution using:

```sh
ffmpeg -i master.mp4 -c:v libx264 -preset fast -crf 18 -pix_fmt yuv420p \
  -threads 4 -an -movflags +faststart video-intro-original-360-4k.mp4
```

The full-resolution copy is about 38 MiB. Intro videos remain excluded from
service-worker precaching. Do not apply the legacy one-megabyte optimization
scripts to this asset: those scripts target the retired video and downscale it.
Bump the shared URL revision when changing the bytes. Verify actual playback
on login in fresh browser storage and on the splash. Keep the matching poster
for delayed or unavailable decoding.

For local first-use AI review, run the mock backend with
`MOCK_AI_FIRST_USE=1 VITE_DEV_MODE=onboarding`. The existing mock installer
password is `password123`; OS onboarding is incomplete, AI providers and
allowance are unset, and ecash starts at zero. These flags affect only the
mock backend. Never add a default password or synthetic balances to the node.
