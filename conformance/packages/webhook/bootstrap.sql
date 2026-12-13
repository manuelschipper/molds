begin;
set local search_path = pg_catalog, public;
select molds_internal.provision_extension_schema('ext_webhook', null);
commit;
