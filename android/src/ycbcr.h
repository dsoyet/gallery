// Shared Android external-format pipeline and dedicated AHB import.
static int setup(Video *v, VkAndroidHardwareBufferFormatPropertiesANDROID *fmt) {
    VkDevice d = v->device;
    v->format = fmt->externalFormat;
    LOG("AHB format=%d external=%llu model=%d range=%d chroma=%d,%d flags=%x", fmt->format,
        (unsigned long long)v->format, fmt->suggestedYcbcrModel, fmt->suggestedYcbcrRange,
        fmt->suggestedXChromaOffset, fmt->suggestedYChromaOffset, fmt->formatFeatures);
    VkExternalFormatANDROID ef = {.sType = VK_STRUCTURE_TYPE_EXTERNAL_FORMAT_ANDROID,
                                  .externalFormat = v->format};
    VkFilter filter =
        (fmt->formatFeatures & VK_FORMAT_FEATURE_SAMPLED_IMAGE_YCBCR_CONVERSION_LINEAR_FILTER_BIT)
            ? VK_FILTER_LINEAR
            : VK_FILTER_NEAREST;
    VkSamplerYcbcrConversionCreateInfo yc = {
        .sType = VK_STRUCTURE_TYPE_SAMPLER_YCBCR_CONVERSION_CREATE_INFO,
        .pNext = &ef,
        .format = VK_FORMAT_UNDEFINED,
        .ycbcrModel = fmt->suggestedYcbcrModel,
        .ycbcrRange = fmt->suggestedYcbcrRange,
        .components = fmt->samplerYcbcrConversionComponents,
        .xChromaOffset = fmt->suggestedXChromaOffset,
        .yChromaOffset = fmt->suggestedYChromaOffset,
        .chromaFilter = filter};
    CHECK(vkCreateSamplerYcbcrConversion(d, &yc, NULL, &v->conversion));
    VkSamplerYcbcrConversionInfo conv = {.sType = VK_STRUCTURE_TYPE_SAMPLER_YCBCR_CONVERSION_INFO,
                                         .conversion = v->conversion};
    VkSamplerCreateInfo sc = {.sType = VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO,
                              .pNext = &conv,
                              .magFilter = filter,
                              .minFilter = filter,
                              .addressModeU = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
                              .addressModeV = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
                              .addressModeW = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE};
    CHECK(vkCreateSampler(d, &sc, NULL, &v->sampler));
    VkDescriptorSetLayoutBinding binding = {0, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1,
                                            VK_SHADER_STAGE_FRAGMENT_BIT, &v->sampler};
    VkDescriptorSetLayoutCreateInfo lc = {.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
                                          .bindingCount = 1,
                                          .pBindings = &binding};
    CHECK(vkCreateDescriptorSetLayout(d, &lc, NULL, &v->layout));
    VkDescriptorPoolSize ps = {VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 4};
    VkDescriptorPoolCreateInfo pool = {.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
                                       .maxSets = 1,
                                       .poolSizeCount = 1,
                                       .pPoolSizes = &ps};
    CHECK(vkCreateDescriptorPool(d, &pool, NULL, &v->descriptors));
    VkDescriptorSetAllocateInfo alloc = {.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
                                         .descriptorPool = v->descriptors,
                                         .descriptorSetCount = 1,
                                         .pSetLayouts = &v->layout};
    CHECK(vkAllocateDescriptorSets(d, &alloc, &v->set));
    VkPushConstantRange range = {VK_SHADER_STAGE_VERTEX_BIT | VK_SHADER_STAGE_FRAGMENT_BIT, 0, VIDEO_PUSH_BYTES};
    VkPipelineLayoutCreateInfo plc = {.sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
                                      .setLayoutCount = 1,
                                      .pSetLayouts = &v->layout,
                                      .pushConstantRangeCount = 1,
                                      .pPushConstantRanges = &range};
    CHECK(vkCreatePipelineLayout(d, &plc, NULL, &v->pl));
    VkPipelineShaderStageCreateInfo stages[2] = {0};
    for (int i = 0; i < 2; i++) {
        VkShaderModuleCreateInfo mc = {.sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
                                       .codeSize = i ? sizeof(frag) : sizeof(vert),
                                       .pCode = i ? frag : vert};
        CHECK(vkCreateShaderModule(d, &mc, NULL, v->shaders + i));
        stages[i].sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO;
        stages[i].stage = i ? VK_SHADER_STAGE_FRAGMENT_BIT : VK_SHADER_STAGE_VERTEX_BIT;
        stages[i].module = v->shaders[i];
        stages[i].pName = "main";
    }
    VkPipelineVertexInputStateCreateInfo vi = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO};
    VkPipelineInputAssemblyStateCreateInfo ia = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,
        .topology = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST};
    VkViewport viewport = {0, 0, v->size.width, v->size.height, 0, 1};
    VkRect2D rect = {{0, 0}, v->size};
    VkPipelineViewportStateCreateInfo vp = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,
        .viewportCount = 1,
        .pViewports = &viewport,
        .scissorCount = 1,
        .pScissors = &rect};
    VkPipelineRasterizationStateCreateInfo rs = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO, .lineWidth = 1};
    VkPipelineMultisampleStateCreateInfo ms = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO, .rasterizationSamples = 1};
    VkPipelineColorBlendAttachmentState a = {.colorWriteMask = 15};
    VkPipelineColorBlendStateCreateInfo blend = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,
        .attachmentCount = 1,
        .pAttachments = &a};
    VkGraphicsPipelineCreateInfo pc = {.sType = VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
                                       .stageCount = 2,
                                       .pStages = stages,
                                       .pVertexInputState = &vi,
                                       .pInputAssemblyState = &ia,
                                       .pViewportState = &vp,
                                       .pRasterizationState = &rs,
                                       .pMultisampleState = &ms,
                                       .pColorBlendState = &blend,
                                       .layout = v->pl,
                                       .renderPass = v->pass};
#ifdef VIDEO_SURFACE
    // Rotation may resize a Surface without changing the decoded image.
    VkDynamicState states[] = {VK_DYNAMIC_STATE_VIEWPORT, VK_DYNAMIC_STATE_SCISSOR};
    VkPipelineDynamicStateCreateInfo dynamic = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO,
        .dynamicStateCount = 2, .pDynamicStates = states};
    if (v->surface) pc.pDynamicState = &dynamic;
#endif
    CHECK(vkCreateGraphicsPipelines(d, VK_NULL_HANDLE, 1, &pc, NULL, &v->pipeline));
    return 1;
fail:
    return 0;
}

// Import once per unique gralloc allocation. The imported memory retains its own reference.
// Only the currently acquired Image may be sampled, even when other imports remain cached.
static Slot *lookup(Video *v, AHardwareBuffer *buffer, uint64_t id) {
    for (unsigned i = 0; i < MAX_IMAGES; i++)
        if (v->slots[i].image && v->slots[i].id == id) return v->slots + i;
    VkDevice d = v->device;
    Slot *slot = v->slots + (v->next++ % MAX_IMAGES);
    clear_slot(d, slot);
    slot->id = id;
    VkAndroidHardwareBufferFormatPropertiesANDROID fmt = {
        .sType = VK_STRUCTURE_TYPE_ANDROID_HARDWARE_BUFFER_FORMAT_PROPERTIES_ANDROID};
    VkAndroidHardwareBufferPropertiesANDROID props = {
        .sType = VK_STRUCTURE_TYPE_ANDROID_HARDWARE_BUFFER_PROPERTIES_ANDROID, .pNext = &fmt};
    CHECK(v->properties(d, buffer, &props));
    REQUIRE(fmt.externalFormat && props.memoryTypeBits &&
            (fmt.formatFeatures & VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT));
    AHardwareBuffer_Desc desc;
    AHardwareBuffer_describe(buffer, &desc);
    REQUIRE(desc.layers == 1 && (desc.usage & AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE));
#ifdef VIDEO_CONFIGURE_BUFFER
    VIDEO_CONFIGURE_BUFFER(v, &fmt, &desc, props.allocationSize);
#endif
    if (!v->pipeline) REQUIRE(setup(v, &fmt));
    REQUIRE(fmt.externalFormat == v->format);
    if (v->next == 1)
        LOG("import width=%u height=%u layers=%u format=%x usage=%llx", desc.width, desc.height,
            desc.layers, desc.format, (unsigned long long)desc.usage);
    VkExternalFormatANDROID ext = {.sType = VK_STRUCTURE_TYPE_EXTERNAL_FORMAT_ANDROID,
                                   .externalFormat = fmt.externalFormat};
    VkExternalMemoryImageCreateInfo em = {
        .sType = VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO,
        .pNext = &ext,
        .handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_ANDROID_HARDWARE_BUFFER_BIT_ANDROID};
    VkImageCreateInfo ic = {.sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
                            .pNext = &em,
                            .imageType = VK_IMAGE_TYPE_2D,
                            .extent = {desc.width, desc.height, 1},
                            .mipLevels = 1,
                            .arrayLayers = 1,
                            .samples = 1,
                            .usage = VK_IMAGE_USAGE_SAMPLED_BIT};
    CHECK(vkCreateImage(d, &ic, NULL, &slot->image));
    VkMemoryDedicatedAllocateInfo dedicated = {
        .sType = VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO, .image = slot->image};
    VkImportAndroidHardwareBufferInfoANDROID import = {
        .sType = VK_STRUCTURE_TYPE_IMPORT_ANDROID_HARDWARE_BUFFER_INFO_ANDROID,
        .pNext = &dedicated,
        .buffer = buffer};
    VkMemoryAllocateInfo ma = {.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                               .pNext = &import,
                               .allocationSize = props.allocationSize,
                               .memoryTypeIndex = __builtin_ctz(props.memoryTypeBits)};
    CHECK(vkAllocateMemory(d, &ma, NULL, &slot->memory));
    CHECK(vkBindImageMemory(d, slot->image, slot->memory, 0));
    VkSamplerYcbcrConversionInfo conv = {.sType = VK_STRUCTURE_TYPE_SAMPLER_YCBCR_CONVERSION_INFO,
                                         .conversion = v->conversion};
    VkImageViewCreateInfo vc = {.sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
                                .pNext = &conv,
                                .image = slot->image,
                                .viewType = VK_IMAGE_VIEW_TYPE_2D,
                                .subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}};
    CHECK(vkCreateImageView(d, &vc, NULL, &slot->view));
    return slot;
fail:
    return NULL;
}
