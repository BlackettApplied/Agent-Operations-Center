CREATE TABLE "model_prices" (
	"model" text NOT NULL,
	"speed" text DEFAULT 'standard' NOT NULL,
	"input" numeric NOT NULL,
	"output" numeric NOT NULL,
	"cache_read" numeric NOT NULL,
	"cache_write_5m" numeric NOT NULL,
	"cache_write_1h" numeric NOT NULL,
	"source" text NOT NULL,
	"fetched_at" timestamp with time zone DEFAULT now() NOT NULL,
	CONSTRAINT "model_prices_model_speed_pk" PRIMARY KEY("model","speed")
);
--> statement-breakpoint
CREATE TABLE "token_usage_minutes" (
	"installation_id" text NOT NULL,
	"machine_id" uuid NOT NULL,
	"provider" text NOT NULL,
	"account" text NOT NULL,
	"model" text NOT NULL,
	"speed" text NOT NULL,
	"bucket_at" timestamp with time zone NOT NULL,
	"uncached_input" bigint DEFAULT 0 NOT NULL,
	"cache_read" bigint DEFAULT 0 NOT NULL,
	"cache_write_5m" bigint DEFAULT 0 NOT NULL,
	"cache_write_1h" bigint DEFAULT 0 NOT NULL,
	"output" bigint DEFAULT 0 NOT NULL,
	"reasoning" bigint DEFAULT 0 NOT NULL,
	"requests" integer DEFAULT 0 NOT NULL,
	"updated_at" timestamp with time zone DEFAULT now() NOT NULL,
	CONSTRAINT "token_usage_minutes_installation_id_provider_account_model_speed_bucket_at_pk" PRIMARY KEY("installation_id","provider","account","model","speed","bucket_at")
);
--> statement-breakpoint
CREATE INDEX "idx_token_usage_minutes_provider_account_bucket_at" ON "token_usage_minutes" USING btree ("provider","account","bucket_at");