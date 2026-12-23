# SPDX-License-Identifier: Apache-2.0
FROM mcr.microsoft.com/dotnet/sdk:10.0@sha256:4ea6fe75dd36706bb6d8c3c293d4c4315840f5d76ea28ac97def77e3ec487fa5
ENV DOTNET_CLI_TELEMETRY_OPTOUT=1 DOTNET_NOLOGO=1 AVALONIA_TELEMETRY_OPTOUT=1
RUN apt-get update && apt-get install -y --no-install-recommends libfontconfig1 fonts-dejavu-core && rm -rf /var/lib/apt/lists/*
RUN git init /opt/munarium && cd /opt/munarium && git remote add origin https://github.com/iokaio/munarium.git && git fetch --depth 1 origin 958c8df42f5b599f53d9d729ab720c43bbe0c209 && git checkout --detach FETCH_HEAD
WORKDIR /app
COPY . .
RUN dotnet restore tests/Policy.Tests.csproj --locked-mode && dotnet restore /opt/munarium/clients/dotnet/tests/Ioka.Munarium.Client.Tests && dotnet restore /opt/munarium/clients/dotnet/tests/Ioka.Munarium.Client.Conformance
RUN dotnet build tests/Policy.Tests.csproj --no-restore -c Release -warnaserror -nodeReuse:false -p:UseSharedCompilation=false \
    && dotnet build /opt/munarium/clients/dotnet/tests/Ioka.Munarium.Client.Tests --no-restore -c Release -warnaserror -nodeReuse:false -p:UseSharedCompilation=false \
    && dotnet build /opt/munarium/clients/dotnet/tests/Ioka.Munarium.Client.Conformance --no-restore -c Release -warnaserror -nodeReuse:false -p:UseSharedCompilation=false \
    && dotnet build-server shutdown
ENTRYPOINT ["dotnet", "/app/Policy.Harness/bin/Release/net10.0/Policy.Harness.dll"]
