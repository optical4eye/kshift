DOCKER ?= docker
.PHONY: build test lockfile

build:
	$(DOCKER) buildx build --target binary --output type=local,dest=target/docker .

test:
	$(DOCKER) buildx build --target test .

lockfile:
	$(DOCKER) buildx build --target lockfile --output type=local,dest=. .
