module \$flip_flop (input CLK, D, output reg Q);
	initial Q = 0;
	always @(posedge CLK) Q <= D;
endmodule
