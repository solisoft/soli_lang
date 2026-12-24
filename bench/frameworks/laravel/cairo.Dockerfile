# The same Laravel application on Cairo (github.com/cairophp/cairo), through its
# Octane driver. The app is copied into the image rather than mounted: the driver
# is two more Composer packages, which the php-fpm and FrankenPHP rows must not load.
FROM docker.io/library/composer:2 AS app
COPY app /var/www/html
WORKDIR /var/www/html
# `composer.lock` keeps every other version; only the driver is added to it.
# A pooled connection must not be a persistent one: PDO hands the same one to
# every caller of a thread, and in fiber mode those are requests in flight.
RUN rm -rf vendor frankenphp bootstrap/cache/*.php \
 && composer require --no-interaction --no-scripts --update-no-dev --ignore-platform-reqs \
      --optimize-autoloader cairophp/laravel-octane:0.6.1 \
 && sed -i 's/PDO::ATTR_PERSISTENT => true/PDO::ATTR_PERSISTENT => false/' config/database.php \
 && mkdir -p bootstrap/cache storage/logs storage/framework/cache storage/framework/sessions storage/framework/views

FROM ghcr.io/cairophp/cairo:0.20.0-php8.5
COPY --from=app --chown=cairo:cairo /var/www/html /var/www/html
COPY jit /bench/jit
WORKDIR /var/www/html
RUN ["cairo", "php", "artisan", "package:discover"]
RUN ["cairo", "php", "artisan", "config:cache"]
RUN ["cairo", "php", "artisan", "route:cache"]
RUN ["cairo", "php", "artisan", "view:cache"]
