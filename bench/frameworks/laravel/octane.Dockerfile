# Laravel Octane on FrankenPHP: the application stays resident between requests,
# where php-fpm rebuilds it every time. Same app, same Eloquent, same Blade —
# only the runtime differs, which is the whole point of the comparison.
# Pinned: `latest` moves to the next PHP, and the rows compare one PHP.
FROM docker.io/dunglas/frankenphp:1.14.3-php8.5.14
RUN install-php-extensions pdo_pgsql opcache pcntl
COPY jit /bench/jit
WORKDIR /var/www/html
