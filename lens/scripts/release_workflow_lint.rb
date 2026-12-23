# SPDX-License-Identifier: Apache-2.0
require 'yaml'

module ReleaseWorkflowLint
  PIN = /\A[^\s@]+@[0-9a-f]{40}\z/
  PUBLISH = /\Ainputs\.publish\z/
  SECRET = /\bsecrets\s*(?:\.\s*([a-zA-Z_][a-zA-Z0-9_]*)|\[\s*([^\]]+)\s*\])/i
  UNSAFE_EXPRESSION = /\$\{\{(?:(?!\}\}).)*(?:\binputs\b|\bsecrets\b|\bvars\b|\bgithub\s*(?:\.\s*event\b|\[\s*['"]event['"])|\btoJSON\s*\()(?:(?!\}\}).)*\}\}/im

  def self.publish_guard?(condition)
    return false unless condition.is_a?(String)
    expression = condition.strip.sub(/\A\$\{\{\s*/, '').sub(/\s*\}\}\z/, '')
    return false if expression.include?('||')
    expression.split('&&').any? { |term| PUBLISH.match?(term.strip) }
  end

  def self.strings(value)
    case value
    when String then [value]
    when Array then value.flat_map { |item| strings(item) }
    when Hash then value.values.flat_map { |item| strings(item) }
    else []
    end
  end

  def self.check(document, name)
    errors = []
    unless document.is_a?(Hash)
      return ["#{name}: expected a workflow mapping"]
    end
    release = File.basename(name).match?(/release/i)
    triggers = document['on'] || document[true]
    if release
      errors << "#{name}: workflow permissions must be empty" unless document['permissions'] == {}
      triggers = { triggers => nil } if triggers.is_a?(String)
      unless triggers.is_a?(Hash) && triggers.keys == ['workflow_dispatch']
        errors << "#{name}: release workflow must only use workflow_dispatch"
      end
    end
    if release
      values = strings(document)
      if values.any? { |value| value.match?(%r{ghcr|github packages}i) }
        errors << "#{name}: forbidden GHCR reference"
      end
      if values.any? { |value| value.match?(%r{gh\s+release\s+(?:create|upload|edit)|gh\s+api\b[^\n]*\breleases\b|release_github\.py|(?:softprops|ncipollo|actions)/[^\s]*release}i) }
        errors << "#{name}: forbidden GitHub release publishing"
      end
      if values.any? do |value|
        value.lines.any? do |line|
          line.match?(%r{\bcurl\b}i) && line.match?(%r{/releases(?:/|\b)}i) &&
            line.match?(%r{(?:-X\s*(?:POST|PUT|PATCH)|--request(?:=|\s+)(?:POST|PUT|PATCH)|--upload-file|\s-T\s|--data(?:-binary|-raw)?(?:=|\s)|\s-d\s)}i)
        end
      end
        errors << "#{name}: forbidden GitHub release publishing"
      end
      if values.any? { |value| value.gsub(/\bdocker\s+push\b/i, 'docker image_push').match?(%r{(?:\b(?:upload|publish|push|scp|rsync)\b|\baws\s+s3\s+cp\b|\bcurl\b[^\n]*(?:--upload-file|\s-T))[^\n]*\.(?:tar(?:\.gz|\.bz2|\.xz|\.zst)?|tgz|zip)\b|release_zip\.py}i) }
        errors << "#{name}: forbidden binary archive publishing"
      end
    end
    jobs = document['jobs']
    return errors + ["#{name}: missing jobs"] unless jobs.is_a?(Hash)

    jobs.each do |job_name, job|
      unless job.is_a?(Hash)
        errors << "#{name}: invalid job #{job_name}"
        next
      end
      permissions = job['permissions']
      if release && permissions.is_a?(Hash) && permissions.key?('packages')
        errors << "#{name}: #{job_name} must not request packages permissions"
      end
      if release && (permissions == 'write-all' || (permissions.is_a?(Hash) && permissions['contents'] == 'write'))
        errors << "#{name}: #{job_name} must not request contents write"
      end
      writes = permissions == 'write-all' || (permissions.is_a?(Hash) && permissions.values.include?('write'))
      secret = strings(job).any? do |value|
        value.scan(SECRET).any? do |dot, bracket|
          reference = dot || bracket.to_s.strip.sub(/\A['"]/, '').sub(/['"]\z/, '')
          reference.upcase != 'GITHUB_TOKEN'
        end
      end
      privileged = job.key?('environment') || writes || secret
      environment = job['environment'].is_a?(Hash) ? job['environment']['name'] : job['environment']
      if release && privileged && (environment != 'release' || !publish_guard?(job['if']))
        errors << "#{name}: #{job_name} needs the release environment and an inputs.publish guard"
      end
      if release
        Array(job['steps']).each do |step|
          next unless step.is_a?(Hash)
          if File.basename(name) == 'release.yml' && step['run'].is_a?(String) &&
             step['run'].match?(%r{\bscripts/release_plan\.py\b}) &&
             (!step['env'].is_a?(Hash) || step['env']['GITHUB_TOKEN'] != '${{ github.token }}')
            errors << "#{name}: #{job_name} release plan step needs step-scoped GITHUB_TOKEN"
          end
          if step['uses'].to_s.match?(%r{\Aactions/upload-artifact@}) && step['with'].is_a?(Hash)
            paths = step['with']['path'].to_s.lines.map(&:strip)
            archives = paths.reject { |path| ['oci-${{ matrix.arch }}.tar', 'oci-cuda.tar'].include?(path) }
            if archives.any? { |path| path.match?(%r{\.(?:tar(?:\.gz|\.bz2|\.xz|\.zst)?|tgz|zip)(?:\s|$)}i) }
              errors << "#{name}: forbidden binary archive publishing"
            end
          end
          if strings([step['run'], step['with']]).any? { |value| UNSAFE_EXPRESSION.match?(value) }
            errors << "#{name}: #{job_name} has an unsafe expression in run or with"
          end
        end
      end
      uses = [job['uses']] + Array(job['steps']).filter_map { |step| step['uses'] if step.is_a?(Hash) }
      uses.compact.each do |action|
        next if action.is_a?(String) && (action.start_with?('./') || PIN.match?(action))
        errors << "#{name}: #{job_name} has an unpinned action"
      end
    end
    errors
  end

  def self.load_file(path)
    check(YAML.safe_load_file(path, permitted_classes: [], aliases: false), path)
  rescue Psych::Exception => e
    ["#{path}: invalid YAML: #{e.message}"]
  end
end

if $PROGRAM_NAME == __FILE__
  paths = Dir.glob('.github/workflows/*.{yml,yaml}')
  errors = paths.flat_map { |path| ReleaseWorkflowLint.load_file(path) }
  warn errors.join("\n") unless errors.empty?
  puts "Workflow lint passed for #{paths.length} files." if errors.empty?
  exit(errors.empty? ? 0 : 1)
end
