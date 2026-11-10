<?php
// Runs only inside the verified installed Nextcloud container as www-data.
// Never changes an account's password or chooses between multiple admins.
define('OC_CONSOLE', 1);
require '/var/www/html/lib/base.php';
try {
    $group = \OC::$server->getGroupManager()->get('admin');
    $users = $group ? array_values(array_filter($group->getUsers(), fn($user) => $user->isEnabled())) : [];
    if (count($users) !== 1) { throw new \RuntimeException('Owner account setup required'); }
    $user = $users[0];
    $random = \OC::$server->get(\OCP\Security\ISecureRandom::class);
    $token = $random->generate(72, \OCP\Security\ISecureRandom::CHAR_UPPER . \OCP\Security\ISecureRandom::CHAR_LOWER . \OCP\Security\ISecureRandom::CHAR_DIGITS);
    $provider = \OC::$server->get(\OC\Authentication\Token\IProvider::class);
    $created = $provider->generateToken($token, $user->getUID(), $user->getUID(), null, 'Archipelago Cloud', \OC\Authentication\Token\IToken::PERMANENT_TOKEN, \OC\Authentication\Token\IToken::DO_NOT_REMEMBER);
    \OC::$server->get(\OCP\EventDispatcher\IEventDispatcher::class)->dispatchTyped(new \OC\Authentication\Events\AppPasswordCreatedEvent($created));
    echo json_encode(['kind' => 'nextcloud', 'login' => $user->getUID(), 'password' => $token], JSON_THROW_ON_ERROR);
} catch (\Throwable $error) {
    // No exception details: upstream failures may contain account secrets.
    fwrite(STDERR, "Cloud authorization unavailable\n");
    exit(1);
}
