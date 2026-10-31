import type { GoalDefinition, GoalStep } from '@/types/goals'

/** Olympus channel limits, in sats. Self-funded and purchased-inbound
 * channels are different products and must not be presented as equivalent. */
export const ZEUS_CHANNEL_MIN_SATS = 150_000
export const ZEUS_CHANNEL_MAX_SATS = 1_500_000
export const ZEUS_INBOUND_MIN_SATS = 100_000
export const ZEUS_INBOUND_MAX_SATS = 10_000_000

export const ZEUS_ICON = '/assets/img/app-icons/zeus.webp'

/**
 * Shared liquidity choice used by every Lightning goal. Inbound bypasses the
 * wallet deposit. Self-funding is gated on IBD with the existing sync timer.
 */
const FUND_WALLET_STEP: GoalStep = {
  id: 'fund-wallet',
  title: 'Choose Inbound or Fund Your Wallet',
  description:
    "Need to receive first? You can buy an inbound channel from Olympus without funding this wallet. Or send bitcoin to your node's on-chain wallet to fund an outbound channel for sending. Wallet funding unlocks once the blockchain is synced.",
  action: 'fund',
  isAutomatic: false,
  icon: '/assets/img/app-icons/bitcoin-knots.webp',
}

export const GOALS: GoalDefinition[] = [
  {
    id: 'instant-business-site',
    title: 'Instant business site',
    subtitle: 'Turn your existing business links into a website with Just Works',
    icon: 'shop',
    category: 'commerce',
    requiredApps: ['justworks'],
    steps: [
      {
        id: 'install-justworks',
        title: 'Install Just Works',
        description: 'A lightweight home for your website and business tools. Uses the existing Just Works services; no Bitcoin node or channel setup is needed.',
        appId: 'justworks',
        action: 'install',
        isAutomatic: true,
      },
      {
        id: 'connect-justworks-site',
        title: 'Create or connect your business site',
        description: 'Start with your existing website or social links, create your page in Just Works, then connect its public link. This step finishes when Just Works confirms the page is published. Owner login stays with Just Works.',
        appId: 'justworks',
        action: 'configure',
        completion: 'app',
        isAutomatic: false,
      },
      {
        id: 'connect-justworks-payments',
        title: 'Receive payments in your Archipelago wallet',
        description: 'Use this node’s Lightning address on your hosted website. Customer payments become ecash in your Archipelago wallet. No Bitcoin node or LND setup is required.',
        appId: 'justworks',
        action: 'configure',
        completion: 'app',
        isAutomatic: false,
      },
    ],
    estimatedTime: '~5–10 min',
    difficulty: 'beginner',
  },
  {
    id: 'external-access', title: 'Allow external connections',
    subtitle: 'Choose FIPS, public web and Tor access for your services',
    icon: 'globe', category: 'network', requiredApps: [],
    route: '/dashboard/setup/external-access', estimatedTime: 'Guided setup', difficulty: 'beginner',
    steps: [{ id: 'external-access', title: 'Configure access', description: 'Choose and verify each connection.', action: 'configure', isAutomatic: false }],
  },
  {
    id: 'non-surveillance-phone', title: 'Get a non surveillance phone',
    subtitle: 'Choose an unlockable Pixel and take control with GrapheneOS',
    icon: 'phone', category: 'identity', requiredApps: [],
    route: '/dashboard/setup/non-surveillance-phone', estimatedTime: 'Browse phones', difficulty: 'beginner',
    steps: [{ id: 'choose-private-phone', title: 'Choose a compatible Pixel', description: 'Check that the bootloader can be unlocked, then install GrapheneOS and lock it again for verified boot.', action: 'info', isAutomatic: false }],
  },
  {
    id: 'publish-website', title: 'Publish a website',
    subtitle: 'Create a website on your node and choose where to publish it',
    icon: 'website', category: 'community', requiredApps: [],
    route: '/dashboard/setup/website', estimatedTime: 'Guided setup', difficulty: 'beginner',
    steps: [{ id: 'publish-website', title: 'Create and publish', description: 'Preview your website and reuse existing connections.', action: 'configure', isAutomatic: false }],
  },
  {
    id: 'open-a-shop',
    title: 'Open a Shop',
    subtitle: 'Accept Bitcoin payments with your own online store',
    icon: 'shop',
    category: 'commerce',
    requiredApps: ['bitcoin-knots', 'lnd', 'btcpay-server'],
    steps: [
      {
        id: 'install-bitcoin',
        title: 'Install Bitcoin Node',
        description: 'Bitcoin Knots validates transactions and maintains the blockchain on your hardware. This is the foundation of your sovereign payment stack.',
        appId: 'bitcoin-knots',
        action: 'install',
        isAutomatic: true,
      },
      {
        id: 'install-lnd',
        title: 'Install Lightning Network',
        description: 'LND enables instant, low-fee Bitcoin payments through payment channels. Your customers can pay in seconds.',
        appId: 'lnd',
        action: 'install',
        isAutomatic: true,
      },
      { ...FUND_WALLET_STEP },
      {
        id: 'open-zeus-channel',
        title: 'Set Up Your First Channel',
        description:
          'Review your liquidity and finish opening the right channel: purchased inbound capacity for receiving, or a locally funded outbound channel for sending.',
        action: 'configure',
        isAutomatic: false,
        icon: ZEUS_ICON,
        ctaLabel: 'Open a channel',
      },
      {
        id: 'install-btcpay',
        title: 'Install BTCPay Server',
        description: 'BTCPay Server is your self-hosted payment processor. Create invoices, manage your store, and accept payments — all without middlemen.',
        appId: 'btcpay-server',
        action: 'install',
        isAutomatic: true,
      },
      {
        id: 'configure-store',
        title: 'Set Up Your Store',
        description: 'Create your store, set your currency, and customize your payment page. BTCPay will open so you can configure everything.',
        appId: 'btcpay-server',
        action: 'configure',
        isAutomatic: false,
      },
    ],
    estimatedTime: '~45 min + sync time',
    difficulty: 'beginner',
  },
  {
    id: 'accept-payments',
    title: 'Accept Payments',
    subtitle: 'Receive Bitcoin and Lightning payments directly',
    icon: 'payments',
    category: 'payments',
    requiredApps: ['bitcoin-knots', 'lnd'],
    steps: [
      {
        id: 'install-bitcoin',
        title: 'Install Bitcoin Node',
        description: 'Your own Bitcoin node verifies every transaction independently. No trust required.',
        appId: 'bitcoin-knots',
        action: 'install',
        isAutomatic: true,
      },
      {
        id: 'install-lnd',
        title: 'Install Lightning Network',
        description: 'Lightning enables instant payments with tiny fees. Perfect for everyday transactions.',
        appId: 'lnd',
        action: 'install',
        isAutomatic: true,
      },
      { ...FUND_WALLET_STEP },
      {
        id: 'open-channel',
        title: 'Set Up Your First Channel',
        description:
          'Review your liquidity and finish opening the right channel: purchased inbound capacity for receiving, or a locally funded outbound channel for sending.',
        action: 'configure',
        isAutomatic: false,
        icon: ZEUS_ICON,
        ctaLabel: 'Open a channel',
      },
    ],
    estimatedTime: '~30 min + sync time',
    difficulty: 'beginner',
  },
  {
    id: 'store-files',
    title: 'Store My Files',
    subtitle: 'Personal cloud storage and file sync',
    icon: 'files',
    category: 'storage',
    requiredApps: ['nextcloud'],
    steps: [
      {
        id: 'install-nextcloud',
        title: 'Install Cloud Storage',
        description: 'Nextcloud gives you a full cloud storage platform — files, calendars, contacts, and more. Like Dropbox, but sovereign.',
        appId: 'nextcloud',
        action: 'install',
        isAutomatic: true,
      },
      {
        id: 'configure-nextcloud',
        title: 'Set Up Your Cloud',
        description: 'Create your admin account and configure storage. Nextcloud will open for you to complete setup.',
        appId: 'nextcloud',
        action: 'configure',
        isAutomatic: false,
      },
      {
        id: 'sync-setup',
        title: 'Sync Your Devices',
        description: 'Install the Nextcloud app on your phone and computer to keep your files in sync across all devices.',
        action: 'info',
        isAutomatic: false,
      },
    ],
    estimatedTime: '~20 min',
    difficulty: 'beginner',
  },
  {
    id: 'run-lightning-node',
    title: 'Run a Lightning Node',
    subtitle: 'Route payments and earn sats on the Lightning Network',
    icon: 'lightning',
    category: 'network',
    requiredApps: ['bitcoin-knots', 'lnd'],
    steps: [
      {
        id: 'install-bitcoin',
        title: 'Install Bitcoin Node',
        description: 'The Bitcoin blockchain is the settlement layer. Your node needs to sync the full chain before Lightning can start.',
        appId: 'bitcoin-knots',
        action: 'install',
        isAutomatic: true,
      },
      {
        id: 'install-lnd',
        title: 'Install LND',
        description: 'LND is a full Lightning Network node. You can route payments for others and earn routing fees.',
        appId: 'lnd',
        action: 'install',
        isAutomatic: true,
      },
      { ...FUND_WALLET_STEP },
      {
        id: 'open-channels',
        title: 'Open Payment Channels',
        description:
          'Choose purchased inbound liquidity for receiving or fund outbound channels for sending. A balanced routing node eventually needs liquidity in both directions and more than one well-connected peer.',
        action: 'configure',
        isAutomatic: false,
        icon: ZEUS_ICON,
        ctaLabel: 'Open a channel',
      },
      {
        id: 'verify-routing',
        title: 'Verify Routing Readiness',
        description: 'Check for active channels to different peers and liquidity in both directions. This checks prerequisites, not whether a payment has actually routed or whether routing fees will be earned.',
        action: 'verify',
        isAutomatic: true,
      },
    ],
    estimatedTime: '~40 min + sync time',
    difficulty: 'intermediate',
  },
  {
    id: 'setup-fedimint',
    title: 'Create a Community',
    subtitle: 'Start a Fedimint federation for private, scalable Bitcoin',
    icon: 'community',
    category: 'community',
    requiredApps: ['bitcoin-knots', 'fedimint'],
    steps: [
      {
        id: 'install-bitcoin',
        title: 'Install Bitcoin Node',
        description: 'Bitcoin Knots provides the base layer that Fedimint connects to for on-chain transactions and consensus.',
        appId: 'bitcoin-knots',
        action: 'install',
        isAutomatic: true,
      },
      {
        id: 'install-fedimint',
        title: 'Install Fedimint',
        description: 'Fedimint is a federated Bitcoin mint. Guardians collectively manage funds using threshold signatures — no single point of failure.',
        appId: 'fedimint',
        action: 'install',
        isAutomatic: true,
      },
      {
        id: 'configure-guardian',
        title: 'Set Up Guardian UI',
        description: 'Open the Guardian UI (port 8175) to configure your federation name, set the guardian threshold, and initialize the mint.',
        appId: 'fedimint',
        action: 'configure',
        isAutomatic: false,
      },
      {
        id: 'share-invite',
        title: 'Share Invite Code',
        description: 'Generate and share your federation invite code with community members so they can join and start using ecash.',
        action: 'info',
        isAutomatic: false,
      },
    ],
    estimatedTime: '~30 min + sync time',
    difficulty: 'intermediate',
  },
  {
    id: 'create-identity',
    title: 'Create another Identity',
    subtitle: 'Sovereign digital identity with DID and Nostr',
    icon: 'identity',
    category: 'identity',
    requiredApps: [],
    steps: [
      {
        id: 'generate-did',
        title: 'Generate Your Identity',
        description: 'Your server creates a cryptographic identity (DID) that you own and control. No company can revoke it.',
        action: 'verify',
        isAutomatic: true,
      },
      {
        id: 'setup-nostr',
        title: 'Set Up Nostr Profile',
        description: 'Publish your identity to the Nostr network. This lets you sign into Nostr-compatible apps directly from your server.',
        action: 'configure',
        isAutomatic: false,
      },
      {
        id: 'export-identity',
        title: 'Export Your Identity',
        description: 'Save your identity credentials for backup. This is your portable sovereign identity — take it anywhere.',
        action: 'info',
        isAutomatic: false,
      },
    ],
    estimatedTime: '~5 min',
    difficulty: 'beginner',
  },
  {
    id: 'back-up-everything',
    title: 'Back Up Everything',
    subtitle: 'Encrypted backup of your entire node',
    icon: 'backup',
    category: 'backup',
    requiredApps: [],
    steps: [
      {
        id: 'create-passphrase',
        title: 'Create a Passphrase',
        description: 'Choose a strong passphrase to encrypt your backup. Without this passphrase, nobody can access your data — not even us.',
        action: 'configure',
        isAutomatic: false,
      },
      {
        id: 'create-backup',
        title: 'Create Encrypted Backup',
        description: 'Your server will create a complete encrypted backup of all your data, keys, and configuration.',
        action: 'verify',
        isAutomatic: true,
      },
      {
        id: 'save-backup',
        title: 'Save Your Backup',
        description: 'Download your encrypted backup file and store it somewhere safe. Consider keeping a copy on a USB drive and in the cloud.',
        action: 'info',
        isAutomatic: false,
      },
    ],
    estimatedTime: '~10 min',
    difficulty: 'beginner',
  },
]

export function getGoalById(id: string): GoalDefinition | undefined {
  return GOALS.find((g) => g.id === id)
}
