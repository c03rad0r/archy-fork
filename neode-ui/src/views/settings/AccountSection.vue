<script setup lang="ts">
import ChangePasswordSection from './ChangePasswordSection.vue'
import TwoFactorSection from './TwoFactorSection.vue'
import LoginSignersSection from './LoginSignersSection.vue'
import SessionTimeoutSection from './SessionTimeoutSection.vue'
</script>

<template>
  <section class="glass-card px-6 py-6 mb-6" aria-label="Password">
    <h2 class="text-lg font-semibold mb-4">Password</h2>
    <ChangePasswordSection />
  </section>
  <section class="glass-card px-6 py-6 mb-6" aria-label="Two-Factor Authentication"><TwoFactorSection /></section>
  <section class="glass-card px-6 py-6 mb-6" aria-label="Login signers"><LoginSignersSection /></section>
  <section class="glass-card px-6 py-6 mb-6" aria-label="Session and spending security"><SessionTimeoutSection /></section>
</template>
