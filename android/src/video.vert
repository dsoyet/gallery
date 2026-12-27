#version 450
layout(push_constant) uniform Params {vec2 crop; vec2 angles; float fov; float eye;} pc;
layout(location=0) out vec3 ray;
void main(){
    vec2 p=vec2((gl_VertexIndex<<1)&2,gl_VertexIndex&2);
    gl_Position=vec4(p*2.-1.,0,1);
    p=(p-.5)*pc.crop;
    ray=vec3(p+.5,1);
    if(pc.eye>0.){
        vec2 s=sin(pc.angles),c=cos(pc.angles);
        p*=2.*vec2(16./9.,1)*tan(pc.fov*.5);
        float z=c.y-s.y*p.y;
        ray=vec3(c.x*p.x+s.x*z,c.y*p.y+s.y,c.x*z-s.x*p.x);
    }
}
