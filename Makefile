DOCKER ?= docker
.PHONY: build test coverage lockfile

build:
	$(DOCKER) buildx build --target binary --output type=local,dest=target/docker .

test:
	$(DOCKER) buildx build --target test .

coverage:
	$(DOCKER) buildx build --target coverage --output type=local,dest=target/coverage .

lockfile:
	$(DOCKER) buildx build --target lockfile --output type=local,dest=. .
